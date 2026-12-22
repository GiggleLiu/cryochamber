import { render, screen, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { ProjectsView, foldedLabel } from './ProjectsView'
import { useAppStore, resetAppStore, type Connection } from '../store/appStore'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { appRuntime, setAppRuntime } from '../lib/appBoot'
import { HubClient } from '../api/hubClient'
import type { Chamber, ChamberMessage } from '../api/types'

function chamber(id: string, name = id, extra: Partial<Chamber> = {}): Chamber {
  return {
    id,
    name,
    running: false,
    agentRunning: false,
    nextWakeDisplay: null,
    completed: false,
    archived: false,
    hasOpenQuestion: false,
    ...extra,
  }
}

function msg(n: number, chamberId = 'cham-a', sender = 'agent', body = `m${n}`): ChamberMessage {
  return {
    id: `outbox/${n}.md`,
    chamberId,
    direction: 'outbox',
    sender,
    subject: '',
    body,
    timestamp: `2026-08-15T10:0${n}:00`,
    session: null,
    isQuestion: false,
  }
}

beforeEach(() => {
  resetAppStore()
  useAppStore.setState({
    chambers: [chamber('cham-a', 'alpha'), chamber('cham-b', 'beta')],
    selfName: 'me',
    connection: 'live',
  })
})

test('unread is what sits above the watermark, from anyone but us', () => {
  useAppStore.setState({
    messagesByChamber: { 'cham-a': [msg(1), msg(2, 'cham-a', 'me'), msg(3)] },
    lastReadByChamber: {},
  })
  render(<ProjectsView />)
  expect(screen.getByText('alpha')).toBeInTheDocument()
  expect(screen.getByLabelText('2 unread')).toHaveTextContent('2')
})

test('a watermark at the newest message clears the badge', () => {
  useAppStore.setState({
    messagesByChamber: { 'cham-a': [msg(1), msg(2)] },
    lastReadByChamber: { 'cham-a': '2026-08-15T10:02:00 outbox/2.md' },
  })
  render(<ProjectsView />)
  expect(screen.queryByLabelText(/unread/)).toBeNull()
})

test('tapping a card navigates to the conversation by chamber id', async () => {
  render(<ProjectsView />)
  await userEvent.click(screen.getByRole('button', { name: /alpha/ }))
  expect(useAppStore.getState().view).toEqual({ name: 'conversation', chamberId: 'cham-a' })
})

test('gear opens settings', async () => {
  render(<ProjectsView />)
  await userEvent.click(screen.getByRole('button', { name: /settings/i }))
  expect(useAppStore.getState().settingsOpen).toBe(true)
})

test('empty state message when nothing visible', () => {
  useAppStore.setState({ chambers: [] })
  render(<ProjectsView />)
  expect(screen.getByText(/no chambers yet/i)).toBeInTheDocument()
})

test('skeleton rows stand in for the list until the first register lands', () => {
  useAppStore.setState({ chambers: [], connection: 'connecting' })
  const { container } = render(<ProjectsView />)
  expect(container.querySelectorAll('.skeleton-row').length).toBeGreaterThan(0)
  expect(screen.queryByText(/no chambers yet/i)).toBeNull()
})

describe('agent status dots', () => {
  test('one dot per project, labelled by state', () => {
    useAppStore.setState({
      chambers: [
        chamber('cham-a', 'alpha', { running: true, agentRunning: true }),
        chamber('cham-b', 'beta', { running: true }),
        chamber('cham-c', 'gamma'),
      ],
    })
    const { container } = render(<ProjectsView />)
    expect(screen.getByLabelText('agent working')).toHaveClass('is-awake')
    expect(screen.getByLabelText('chamber running, agent asleep')).toHaveClass('is-running')
    const stopped = screen.getByLabelText('chamber stopped')
    expect(stopped).not.toHaveClass('is-awake')
    expect(stopped).not.toHaveClass('is-running')
    expect(container.querySelectorAll('.status-dot')).toHaveLength(3)
  })

  test('the dot reads before the name, not on the tile', () => {
    // Liveness answered at a glance is the whole point: it must sit on the
    // name line the eye already reads, ahead of the name itself.
    useAppStore.setState({ chambers: [chamber('cham-a', 'alpha', { running: true })] })
    const { container } = render(<ProjectsView />)
    const head = container.querySelector('.stream-head')
    expect(head?.firstElementChild).toHaveClass('status-dot')
    expect(head?.children[1]).toHaveTextContent('alpha')
  })
})

test('the last message is the row preview', () => {
  useAppStore.setState({
    messagesByChamber: {
      'cham-a': [msg(5, 'cham-a', 'agent', '<p>Sweep <strong>finished</strong>.</p>')],
    },
  })
  render(<ProjectsView />)
  expect(screen.getByText('Sweep finished.')).toBeInTheDocument()
})

describe('new chamber', () => {
  test('an owner gets a + button that opens the sheet', async () => {
    useAppStore.setState({ hubRole: 'owner' })
    render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: 'New chamber' }))
    expect(await screen.findByRole('dialog', { name: 'New chamber' })).toBeInTheDocument()
  })

  test('a guest sees the + button and tapping it opens creation guidance (browser mode)', async () => {
    useAppStore.setState({ hubRole: 'invite' })
    render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: 'New chamber' }))
    expect(screen.queryByRole('dialog', { name: 'New chamber' })).toBeNull()
    const guide = await screen.findByRole('dialog', { name: 'How to create a chamber' })
    expect(guide).toBeInTheDocument()
    expect(guide).toHaveTextContent(/chamber invite link/i)
    expect(guide).toHaveTextContent(/cryohub token owner/i)
    const setupLink = screen.getByRole('link', { name: /Set up your own Cryohub/i })
    expect(setupLink).toHaveAttribute(
      'href',
      'https://giggleliu.github.io/cryochamber/guide/getting-started.html',
    )
    expect(setupLink).toHaveAttribute('target', '_blank')
    expect(setupLink).toHaveAttribute('rel', 'noopener noreferrer')
    await userEvent.click(screen.getByRole('button', { name: 'Open Settings' }))
    expect(useAppStore.getState().settingsOpen).toBe(true)
    expect(screen.queryByRole('dialog', { name: 'How to create a chamber' })).toBeNull()
  })

  test('a session whose role is unknown sees no + button', () => {
    render(<ProjectsView />)
    expect(screen.queryByRole('button', { name: 'New chamber' })).toBeNull()
  })

  test('in app mode, owning any hub is enough to reach the sheet', async () => {
    const hub = makeHubAccount({
      url: 'https://a.example', label: 'Alpha hub', token: 'ka', role: 'owner',
      trust: { kind: 'https' },
    })
    // App mode has no session-wide role: `hubRole` stays null and the answer
    // comes from the hubs this token owns.
    useAppStore.setState({
      mode: 'app', creds: null, hubs: [hub], roleByHub: { [hub.id]: 'owner' },
    })
    render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: 'New chamber' }))
    expect(await screen.findByRole('dialog', { name: 'New chamber' })).toBeInTheDocument()
  })

  test('in app mode, a guest on every hub sees + guidance with Add owner hub action', async () => {
    const hub = makeHubAccount({
      url: 'https://a.example', label: 'Alpha hub', token: 'ka', trust: { kind: 'https' },
    })
    useAppStore.setState({
      mode: 'app', creds: null, hubs: [hub], roleByHub: { [hub.id]: 'invite' },
    })
    render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: 'New chamber' }))
    expect(screen.queryByRole('dialog', { name: 'New chamber' })).toBeNull()
    expect(await screen.findByRole('dialog', { name: 'How to create a chamber' })).toBeInTheDocument()
    const setupLink = screen.getByRole('link', { name: /Set up your own Cryohub/i })
    expect(setupLink).toHaveAttribute(
      'href',
      'https://giggleliu.github.io/cryochamber/guide/getting-started.html',
    )
    expect(setupLink).toHaveAttribute('target', '_blank')
    expect(setupLink).toHaveAttribute('rel', 'noopener noreferrer')
    await userEvent.click(screen.getByRole('button', { name: 'Add owner hub' }))
    expect(await screen.findByRole('dialog', { name: 'Add hub' })).toBeInTheDocument()
  })

  test('dismissing a pending Add owner hub attempt prevents persisting it or targeting the wrong hub', async () => {
    const guestHub = makeHubAccount({
      url: 'https://guest.example', label: 'Guest hub', token: 'kg', role: 'invite',
      trust: { kind: 'https' },
    })
    let resolveFirstWhoami!: (res: Response) => void
    const fetchByHost = (url: string) =>
      vi.fn(async (reqUrl: RequestInfo | URL) => {
        const u = String(reqUrl)
        if (u.endsWith('/api/whoami')) {
          if (url === 'https://first.example') {
            return new Promise<Response>((resolve) => {
              resolveFirstWhoami = resolve
            })
          }
          return new Response(JSON.stringify({ role: 'owner', name: 'Owner' }), { status: 200 })
        }
        return new Response(JSON.stringify({ default_agent: 'pi' }), { status: 200 })
      }) as unknown as typeof fetch
    const prevRuntime = appRuntime()
    const backend = new MemoryHubsBackend()
    await backend.save([guestHub])
    setAppRuntime({
      backend,
      transportFor: (account) => fetchByHost(account.url),
    })
    try {
      useAppStore
        .getState()
        .initApp(
          [guestHub],
          backend,
          (h) => new HubClient({ token: h.token, baseUrl: h.url, fetch: fetchByHost(h.url) }),
        )
      useAppStore.setState({ creds: null, roleByHub: { [guestHub.id]: 'invite' } })

      render(<ProjectsView />)
      await userEvent.click(screen.getByRole('button', { name: 'New chamber' }))
      await userEvent.click(screen.getByRole('button', { name: 'Add owner hub' }))

      // Start first owner verification, then dismiss the Add hub sheet before it resolves.
      const firstDialog = await screen.findByRole('dialog', { name: 'Add hub' })
      await userEvent.type(within(firstDialog).getByLabelText(/hub address/i), 'https://first.example')
      await userEvent.type(within(firstDialog).getByLabelText(/access token/i), 'tok-first')
      await userEvent.click(within(firstDialog).getByRole('button', { name: 'Add chamber' }))
      await userEvent.click(within(firstDialog).getByRole('button', { name: 'Close' }))

      // Now open a second attempt and add second.example.
      await userEvent.click(screen.getByRole('button', { name: 'Add owner hub' }))
      const secondDialog = await screen.findByRole('dialog', { name: 'Add hub' })
      await userEvent.type(within(secondDialog).getByLabelText(/hub address/i), 'https://second.example')
      await userEvent.type(within(secondDialog).getByLabelText(/access token/i), 'tok-second')
      await userEvent.click(within(secondDialog).getByRole('button', { name: 'Add chamber' }))

      // Resolve the dismissed first attempt concurrently; it must NOT be persisted.
      resolveFirstWhoami(new Response(JSON.stringify({ role: 'owner', name: 'First' }), { status: 200 }))
      expect(await screen.findByRole('dialog', { name: 'New chamber' })).toBeInTheDocument()
      await new Promise((r) => setTimeout(r, 20))
      expect(useAppStore.getState().hubs.map((h) => h.url)).toEqual([
        'https://guest.example',
        'https://second.example',
      ])
    } finally {
      setAppRuntime(prevRuntime)
    }
  })

  test('adding a second owner hub from the guest flow targets that newly added hub in New chamber', async () => {
    const guestHub = makeHubAccount({
      url: 'https://guest.example', label: 'Guest hub', token: 'kg', role: 'invite',
      trust: { kind: 'https' },
    })
    const existingOwner = makeHubAccount({
      url: 'https://first-owner.example', label: 'First owner', token: 'ko1', role: 'owner',
      trust: { kind: 'https' },
    })
    const fetchFor = vi.fn(async (reqUrl: RequestInfo | URL) => {
      const u = String(reqUrl)
      if (u.endsWith('/api/whoami')) {
        return new Response(JSON.stringify({ role: 'owner', name: 'Second' }), { status: 200 })
      }
      return new Response(JSON.stringify({ default_agent: 'pi' }), { status: 200 })
    }) as unknown as typeof fetch
    const prevRuntime = appRuntime()
    const backend = new MemoryHubsBackend()
    await backend.save([guestHub])
    setAppRuntime({ backend, transportFor: () => fetchFor })
    try {
      useAppStore
        .getState()
        .initApp(
          [guestHub],
          backend,
          (h) => new HubClient({ token: h.token, baseUrl: h.url, fetch: fetchFor }),
        )
      useAppStore.setState({ creds: null, roleByHub: { [guestHub.id]: 'invite' } })

      render(<ProjectsView />)
      await userEvent.click(screen.getByRole('button', { name: 'New chamber' }))
      await userEvent.click(screen.getByRole('button', { name: 'Add owner hub' }))

      // Simulate another owner hub arriving in the store before the user's Add hub finishes,
      // so two owned hubs exist when NewChamberSheet opens.
      await useAppStore.getState().addHub(existingOwner)

      const addDialog = await screen.findByRole('dialog', { name: 'Add hub' })
      await userEvent.type(within(addDialog).getByLabelText(/hub address/i), 'https://second-owner.example')
      await userEvent.type(within(addDialog).getByLabelText(/access token/i), 'tok-second')
      await userEvent.click(within(addDialog).getByRole('button', { name: 'Add chamber' }))

      const newDialog = await screen.findByRole('dialog', { name: 'New chamber' })
      const secondHub = useAppStore.getState().hubs.find((h) => h.url === 'https://second-owner.example')!
      expect(within(newDialog).getByRole('combobox', { name: 'Hub' })).toHaveValue(secondHub.id)
    } finally {
      setAppRuntime(prevRuntime)
    }
  })
})

describe('groups, badge and meta line', () => {
  const MIXED = [
    chamber('cham-a', 'alpha', { running: true, agentRunning: true }),
    chamber('cham-b', 'beta', { completed: true }),
    chamber('cham-c', 'gamma', { archived: true }),
  ]

  test('completed and archived chambers are hidden until the owner asks for them', () => {
    useAppStore.setState({ chambers: MIXED, hubRole: 'owner', showCompletedArchived: false })
    render(<ProjectsView />)
    expect(screen.getByText('alpha')).toBeInTheDocument()
    expect(screen.queryByText('beta')).toBeNull()
    expect(screen.queryByText('gamma')).toBeNull()
  })

  test('with the toggle on they appear as their own collapsed groups', () => {
    useAppStore.setState({ chambers: MIXED, hubRole: 'owner', showCompletedArchived: true })
    const { container } = render(<ProjectsView />)
    expect(screen.getByText('Completed (1)')).toBeInTheDocument()
    expect(screen.getByText('Archived (1)')).toBeInTheDocument()
    expect(screen.getByText('beta')).toBeInTheDocument()
    // Collapsed by default: the fold exists and is closed.
    expect(container.querySelectorAll('details.stream-group')).toHaveLength(2)
    expect(container.querySelector('details.stream-group')?.hasAttribute('open')).toBe(false)
  })

  test('a guest never sees the groups even with the flag set', () => {
    useAppStore.setState({ chambers: MIXED, hubRole: 'invite', showCompletedArchived: true })
    const { container } = render(<ProjectsView />)
    expect(screen.queryByText(/^Completed/)).toBeNull()
    expect(screen.queryByText(/^Archived/)).toBeNull()
    expect(container.querySelector('details.stream-group')).toBeNull()
  })

  test('a guest still sees their completed and archived chambers as ordinary rows', () => {
    useAppStore.setState({ chambers: MIXED, hubRole: 'invite', showCompletedArchived: false })
    const { container } = render(<ProjectsView />)
    // The owner-only fold is not a filter for anyone else: a guest scoped to a
    // finished chamber would otherwise be left staring at an empty list.
    expect(screen.getByText('alpha')).toBeInTheDocument()
    expect(screen.getByText('beta')).toBeInTheDocument()
    expect(screen.getByText('gamma')).toBeInTheDocument()
    expect(container.querySelectorAll('ul.stream-list')).toHaveLength(1)
  })

  test('legacy hasOpenQuestion flag does not render a ? badge', () => {
    useAppStore.setState({
      chambers: [chamber('cham-a', 'alpha', { hasOpenQuestion: true })],
    })
    render(<ProjectsView />)
    expect(screen.queryByText('?')).toBeNull()
    expect(screen.queryByTitle(/Open question/i)).toBeNull()
  })

  test('a running chamber shows its next wake; a stopped one does not', () => {
    // A stopped chamber's `nextWakeDisplay` is already nulled at the client
    // boundary, so the list has nothing stale to print.
    useAppStore.setState({
      chambers: [
        chamber('cham-a', 'alpha', { running: true, nextWakeDisplay: 'in 2 h' }),
        chamber('cham-b', 'beta', { running: false, nextWakeDisplay: null }),
      ],
    })
    render(<ProjectsView />)
    expect(screen.getByText('next wake in 2 h')).toBeInTheDocument()
    expect(screen.getAllByText(/next wake/)).toHaveLength(1)
  })
})

describe('the folded chambers are always accounted for', () => {
  const MIXED_ACTIVE = [
    chamber('cham-a', 'alpha'),
    chamber('cham-b', 'beta', { completed: true }),
    chamber('cham-c', 'gamma', { archived: true }),
  ]

  test('a reveal row counts what the toggle is hiding', () => {
    // The old empty-state hint only fired when nothing active was left, so a
    // single active chamber was enough to make a completed one look lost.
    useAppStore.setState({
      chambers: MIXED_ACTIVE,
      hubRole: 'owner',
      showCompletedArchived: false,
    })
    render(<ProjectsView />)
    expect(screen.getByRole('button', { name: /1 completed · 1 archived/ })).toBeInTheDocument()
  })

  test('tapping it unfolds them in place', async () => {
    useAppStore.setState({
      chambers: MIXED_ACTIVE,
      hubRole: 'owner',
      showCompletedArchived: false,
    })
    render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: /1 completed/ }))
    expect(useAppStore.getState().showCompletedArchived).toBe(true)
    expect(screen.getByText('Completed (1)')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /1 completed ·/ })).toBeNull()
  })

  test('a guest is never shown a fold they do not have', () => {
    useAppStore.setState({
      chambers: MIXED_ACTIVE,
      hubRole: 'invite',
      showCompletedArchived: false,
    })
    render(<ProjectsView />)
    expect(screen.queryByRole('button', { name: /completed/ })).toBeNull()
  })

  test('the row names only the kinds that exist', () => {
    expect(foldedLabel(2, 0)).toBe('2 completed')
    expect(foldedLabel(0, 3)).toBe('3 archived')
    expect(foldedLabel(2, 3)).toBe('2 completed · 3 archived')
  })
})

describe('hub chips in app mode', () => {
  const alpha = makeHubAccount({
    url: 'https://a.example',
    label: 'Alpha hub',
    token: 'ka',
    trust: { kind: 'https' },
  })
  const beta = makeHubAccount({
    url: 'https://b.example',
    label: 'Beta hub',
    token: 'kb',
    trust: { kind: 'https' },
  })

  /** Two hubs, one chamber each, keyed the way the router keys them. */
  function twoHubs(connectionByHub: Record<string, Connection>) {
    useAppStore.setState({
      mode: 'app',
      creds: null,
      hubs: [alpha, beta],
      connectionByHub,
      chambers: [
        chamber(`${alpha.id}:cham-a`, 'alpha', { hubId: alpha.id }),
        chamber(`${beta.id}:cham-b`, 'beta', { hubId: beta.id }),
      ],
    })
  }

  test('every row says which hub it lives on', () => {
    twoHubs({ [alpha.id]: 'live', [beta.id]: 'live' })
    render(<ProjectsView />)
    expect(screen.getByText('Alpha hub')).toBeInTheDocument()
    expect(screen.getByText('Beta hub')).toBeInTheDocument()
    expect(screen.queryByText(/unreachable/)).toBeNull()
  })

  test('a hub that is not live says so on its own rows only', () => {
    twoHubs({ [alpha.id]: 'live', [beta.id]: 'offline' })
    render(<ProjectsView />)
    expect(screen.getByText('Alpha hub')).toBeInTheDocument()
    expect(screen.getByText(/Beta hub · unreachable/)).toBeInTheDocument()
  })

  test('a chip that would always say the same thing is not drawn', () => {
    useAppStore.setState({
      mode: 'app',
      creds: null,
      hubs: [alpha],
      connectionByHub: { [alpha.id]: 'live' },
      chambers: [chamber(`${alpha.id}:cham-a`, 'alpha', { hubId: alpha.id })],
    })
    render(<ProjectsView />)
    expect(screen.queryByText('Alpha hub')).toBeNull()
  })

  test('a hub still connecting claims nothing about being down', () => {
    // "Not live" covers a hub we have simply not heard from yet; calling that
    // unreachable is a verdict on a call still in flight.
    twoHubs({ [alpha.id]: 'live', [beta.id]: 'connecting' })
    render(<ProjectsView />)
    expect(screen.getByText('Beta hub')).toBeInTheDocument()
    expect(screen.queryByText(/unreachable/)).toBeNull()
  })

  test('browser mode has one hub and never chips a row', () => {
    render(<ProjectsView />)
    expect(document.querySelector('.hub-chip')).toBeNull()
  })

  test('the folds follow the role on each row’s own hub', () => {
    // App mode has no session-wide role, so a session-scoped owner check folds
    // nothing — and the Settings switch that offers the fold does nothing.
    useAppStore.setState({
      mode: 'app',
      creds: null,
      hubRole: null,
      hubs: [alpha, beta],
      roleByHub: { [alpha.id]: 'owner', [beta.id]: 'invite' },
      connectionByHub: { [alpha.id]: 'live', [beta.id]: 'live' },
      chambers: [
        chamber(`${alpha.id}:cham-a`, 'alpha done', { hubId: alpha.id, completed: true }),
        chamber(`${beta.id}:cham-b`, 'beta done', { hubId: beta.id, completed: true }),
        chamber(`${beta.id}:cham-c`, 'beta live', { hubId: beta.id }),
      ],
      showCompletedArchived: false,
    })
    render(<ProjectsView />)
    expect(screen.getByRole('heading', { name: 'Owned (1)' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Joined (2)' })).toBeInTheDocument()
    expect(screen.queryByText('alpha done')).toBeNull()
    expect(screen.getByRole('button', { name: /1 completed/ })).toBeInTheDocument()
    // A guest's list is never filed for them: the finished chamber on the hub
    // this token only visits stays a plain row.
    expect(screen.getByText('beta done')).toBeInTheDocument()
  })

  test('overlapping admin and invite links show one owned chamber', () => {
    const admin = makeHubAccount({
      url: 'https://same.example', token: 'admin', role: 'owner', trust: { kind: 'https' },
    })
    const invite = makeHubAccount({
      url: 'https://same.example', token: 'invite', trust: { kind: 'https' },
    })
    useAppStore.setState({
      mode: 'app',
      creds: null,
      hubs: [invite, admin],
      roleByHub: { [invite.id]: 'invite', [admin.id]: 'owner' },
      chambers: [
        chamber(`${invite.id}:shared`, 'shared', { hubId: invite.id }),
        chamber(`${admin.id}:shared`, 'shared', { hubId: admin.id }),
      ],
    })

    render(<ProjectsView />)

    expect(screen.getAllByText('shared')).toHaveLength(1)
    expect(screen.getByRole('heading', { name: 'Owned (1)' })).toBeInTheDocument()
    expect(screen.getByRole('heading', { name: 'Joined (0)' })).toBeInTheDocument()
  })

  test('overlapping Visitor and Collaborator links prefer Collaborator even when Visitor is listed first', () => {
    const visitorHub = makeHubAccount({
      url: 'https://same.example', token: 'vis-tok', role: 'invite', trust: { kind: 'https' },
    })
    const collabHub = makeHubAccount({
      url: 'https://same.example', token: 'col-tok', role: 'invite', trust: { kind: 'https' },
    })
    useAppStore.setState({
      mode: 'app',
      creds: null,
      hubs: [visitorHub, collabHub],
      roleByHub: { [visitorHub.id]: 'invite', [collabHub.id]: 'invite' },
      accessByHub: { [visitorHub.id]: 'visitor', [collabHub.id]: 'collaborator' },
      chambers: [
        chamber(`${visitorHub.id}:shared`, 'shared', { hubId: visitorHub.id }),
        chamber(`${collabHub.id}:shared`, 'shared', { hubId: collabHub.id }),
      ],
      messagesByChamber: {
        [`${collabHub.id}:shared`]: [msg(1, `${collabHub.id}:shared`, 'agent', 'Build passed')],
      },
    })

    render(<ProjectsView />)

    expect(screen.getAllByText('shared')).toHaveLength(1)
    // Kept the Collaborator copy (shows real message preview instead of visitor subtitle).
    expect(screen.getByText('Build passed')).toBeInTheDocument()
    expect(screen.queryByText('Voice call & private feedback')).toBeNull()
  })

  test('the switch unfolds the owned hub’s finished chambers', () => {
    useAppStore.setState({
      mode: 'app',
      creds: null,
      hubRole: null,
      hubs: [alpha, beta],
      roleByHub: { [alpha.id]: 'owner', [beta.id]: 'invite' },
      connectionByHub: { [alpha.id]: 'live', [beta.id]: 'live' },
      chambers: [
        chamber(`${alpha.id}:cham-a`, 'alpha done', { hubId: alpha.id, completed: true }),
        chamber(`${beta.id}:cham-c`, 'beta live', { hubId: beta.id }),
      ],
      showCompletedArchived: true,
    })
    render(<ProjectsView />)
    expect(screen.getByText('alpha done')).toBeInTheDocument()
    expect(screen.getByText(/Completed \(1\)/)).toBeInTheDocument()
  })
})

test('an owner whose chambers are all put away is told where they went', () => {
  useAppStore.setState({
    hubRole: 'owner',
    showCompletedArchived: false,
    chambers: [
      chamber('cham-a', 'done', { completed: true }),
      chamber('cham-b', 'old', { archived: true }),
    ],
  })
  render(<ProjectsView />)
  expect(screen.getByRole('heading', { name: 'No active chambers' })).toBeInTheDocument()
  expect(screen.getByText(/2 completed or archived/)).toBeInTheDocument()
  expect(screen.queryByText('No chambers yet')).toBeNull()
})
