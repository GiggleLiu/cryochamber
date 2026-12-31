import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import {
  NewChamberSheet,
  buildNewChamberPayload,
  chamberNameFromGitUrl,
  validateGitUrlClient,
} from './NewChamberSheet'
import { HubClient } from '../api/hubClient'
import { useAppStore, resetAppStore } from '../store/appStore'
import { makeHubAccount, MemoryHubsBackend, type HubAccount } from '../store/hubs'
import { chamberKey } from '../lib/hubKeys'
import { ApiError } from '../api/types'
import type { Chamber, Credentials } from '../api/types'

const creds: Credentials = { token: 'k', name: 'Owner', role: 'owner' }

const INDEX: Chamber[] = [
  {
    id: 'cham-new',
    name: 'gamma',
    running: true,
    agentRunning: true,
    nextWakeDisplay: null,
    completed: false,
    archived: false,
    hasOpenQuestion: false,
  },
]

function makeHub(defaultAgent = 'pi'): HubClient {
  const client = new HubClient({ token: creds.token, fetch: vi.fn() })
  vi.spyOn(client, 'hostConfig').mockResolvedValue({ default_agent: defaultAgent })
  vi.spyOn(client, 'createChamber').mockResolvedValue({
    id: 'cham-new',
    started: true,
    start_error: null,
  })
  vi.spyOn(client, 'listChambers').mockResolvedValue(INDEX)
  return client
}

beforeEach(() => {
  resetAppStore()
  useAppStore.setState({ creds, hubRole: 'owner', client: makeHub() })
})

test('a name alone is enough, loads default agent, and success re-registers and opens the chamber', async () => {
  const hub = useAppStore.getState().client as HubClient
  const onClose = vi.fn()
  render(<NewChamberSheet onClose={onClose} />)
  expect(screen.queryByText('API key provider')).toBeNull()
  await waitFor(() => expect(screen.getByRole('combobox', { name: 'Agent' })).toHaveValue('pi'))

  await userEvent.type(screen.getByLabelText('Name'), '  gamma  ')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))

  expect(hub.createChamber).toHaveBeenCalledWith({ name: 'gamma', start: true, agent: 'pi' })
  await waitFor(() => expect(hub.listChambers).toHaveBeenCalledTimes(1))
  expect(useAppStore.getState().chambers.map((c) => c.name)).toEqual(['gamma'])
  expect(useAppStore.getState().view).toEqual({ name: 'conversation', chamberId: 'cham-new' })
  expect(onClose).toHaveBeenCalledTimes(1)
})

test('an empty name is refused before any request', async () => {
  const hub = useAppStore.getState().client as HubClient
  render(<NewChamberSheet onClose={() => {}} />)
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))
  expect(await screen.findByRole('alert')).toHaveTextContent('name is empty')
  expect(hub.createChamber).not.toHaveBeenCalled()
})

test('pasting a Git remote link auto-fills Name and submits git_url plus chosen agent', async () => {
  const hub = useAppStore.getState().client as HubClient
  render(<NewChamberSheet onClose={() => {}} />)
  await waitFor(() => expect(screen.getByRole('combobox', { name: 'Agent' })).toHaveValue('pi'))

  await userEvent.type(screen.getByLabelText('Git repo (optional)'), 'https://github.com/GiggleLiu/fugu.git')
  expect(screen.getByLabelText('Name')).toHaveValue('fugu')

  await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Agent' }), 'agy')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))

  expect(hub.createChamber).toHaveBeenCalledWith({
    name: 'fugu',
    start: true,
    agent: 'agy',
    git_url: 'https://github.com/GiggleLiu/fugu.git',
  })
})

test('a manually typed Name is not overwritten when a Git repo URL is entered later', async () => {
  render(<NewChamberSheet onClose={() => {}} />)
  await userEvent.type(screen.getByLabelText('Name'), 'custom-room')
  await userEvent.type(screen.getByLabelText('Git repo (optional)'), 'https://github.com/org/other.git')
  expect(screen.getByLabelText('Name')).toHaveValue('custom-room')
})

test('buildNewChamberPayload and git URL helpers validate every branch', () => {
  expect(chamberNameFromGitUrl('https://github.com/org/fugu.git')).toBe('fugu')
  expect(chamberNameFromGitUrl('git@github.com:org/my-repo.git/')).toBe('my-repo')
  expect(validateGitUrlClient('')).toBeNull()
  expect(validateGitUrlClient('https://github.com/org/repo.git')).toBeNull()
  expect(validateGitUrlClient('ssh://git@github.com/org/repo.git')).toBeNull()
  expect(validateGitUrlClient('git@github.com:org/repo.git')).toBeNull()
  expect(validateGitUrlClient('file:///etc/passwd')).toMatch(/https:\/\//)
  expect(validateGitUrlClient('--upload-pack=sh')).toMatch(/illegal/)
  expect(validateGitUrlClient('ext::sh%20-c%20id')).toMatch(/https:\/\//)
  expect(validateGitUrlClient('ext::sh -c id')).toMatch(/whitespace/)

  expect(buildNewChamberPayload({ name: '   ' })).toBe('name is empty')
  expect(buildNewChamberPayload({ name: 'gamma' })).toEqual({ name: 'gamma', start: true })
  expect(buildNewChamberPayload({ name: 'gamma', gitUrl: 'file:///tmp/x' })).toMatch(/https:\/\//)
  expect(
    buildNewChamberPayload({
      name: 'gamma',
      agent: 'codex',
      gitUrl: 'git@github.com:org/gamma.git',
    }),
  ).toEqual({
    name: 'gamma',
    start: true,
    agent: 'codex',
    git_url: 'git@github.com:org/gamma.git',
  })
})

test('the hub error is shown verbatim and the form stays open', async () => {
  const hub = useAppStore.getState().client as HubClient
  vi.mocked(hub.createChamber).mockRejectedValue(new ApiError(400, 'chamber already exists'))
  const onClose = vi.fn()
  render(<NewChamberSheet onClose={onClose} />)
  await userEvent.type(screen.getByLabelText('Name'), 'gamma')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))
  expect(await screen.findByRole('alert')).toHaveTextContent('chamber already exists')
  expect(onClose).not.toHaveBeenCalled()
  expect(screen.getByRole('button', { name: 'Create and start' })).toBeEnabled()
})

test('a 401 shows no inline error — the client already signed out', async () => {
  const hub = useAppStore.getState().client as HubClient
  vi.mocked(hub.createChamber).mockRejectedValue(new ApiError(401, 'HTTP 401'))
  render(<NewChamberSheet onClose={() => {}} />)
  await userEvent.type(screen.getByLabelText('Name'), 'gamma')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))
  await waitFor(() => expect(hub.createChamber).toHaveBeenCalled())
  expect(screen.queryByRole('alert')).toBeNull()
})

test('closing while a create is in flight waits for the outcome', async () => {
  const hub = useAppStore.getState().client as HubClient
  let reject!: (e: unknown) => void
  vi.mocked(hub.createChamber).mockReturnValue(new Promise((_, r) => { reject = r }))
  const onClose = vi.fn()
  render(<NewChamberSheet onClose={onClose} />)
  await userEvent.type(screen.getByLabelText('Name'), 'gamma')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))
  await userEvent.click(screen.getByRole('button', { name: 'Close' }))
  expect(onClose).not.toHaveBeenCalled()
  reject(new ApiError(400, 'chamber already exists'))
  expect(await screen.findByRole('alert')).toHaveTextContent('chamber already exists')
  await userEvent.click(screen.getByRole('button', { name: 'Close' }))
  expect(onClose).toHaveBeenCalledTimes(1)
})

describe('app mode', () => {
  const alpha = makeHubAccount({
    url: 'https://a.example', label: 'Alpha hub', token: 'ka', role: 'owner',
    trust: { kind: 'https' },
  })
  const beta = makeHubAccount({
    url: 'https://b.example', label: 'Beta hub', token: 'kb', role: 'owner',
    trust: { kind: 'https' },
  })

  function enterAppMode(
    hubs: HubAccount[] = [alpha, beta],
    roleByHub?: Record<string, 'owner' | 'invite'>,
  ) {
    const clients = new Map<string, HubClient>()
    for (const h of hubs) {
      const client = new HubClient({ token: h.token, baseUrl: h.url, fetch: vi.fn() })
      vi.spyOn(client, 'hostConfig').mockResolvedValue({
        default_agent: h.id === beta.id ? 'codex' : 'pi',
      })
      vi.spyOn(client, 'createChamber').mockResolvedValue({
        id: 'cham-new', started: true, start_error: null,
      })
      vi.spyOn(client, 'listChambers').mockResolvedValue(INDEX)
      clients.set(h.id, client)
    }
    useAppStore.getState().initApp(hubs, new MemoryHubsBackend(), (h) => clients.get(h.id)!)
    useAppStore.setState({ creds: null, ...(roleByHub ? { roleByHub } : {}) })
    return clients
  }

  test('the create goes to the hub the select names, under that hub\'s key', async () => {
    const clients = enterAppMode()
    render(<NewChamberSheet onClose={() => {}} />)
    await userEvent.selectOptions(screen.getByRole('combobox', { name: 'Hub' }), beta.id)
    await waitFor(() =>
      expect(screen.getByRole('combobox', { name: 'Agent' })).toHaveValue('codex'),
    )
    await userEvent.type(screen.getByLabelText('Name'), 'gamma')
    await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))

    expect(clients.get(beta.id)!.createChamber).toHaveBeenCalledWith({
      name: 'gamma',
      start: true,
      agent: 'codex',
    })
    expect(clients.get(alpha.id)!.createChamber).not.toHaveBeenCalled()
    const key = chamberKey(beta.id, 'cham-new')
    await waitFor(() =>
      expect(useAppStore.getState().view).toEqual({ name: 'conversation', chamberId: key }),
    )
    expect(useAppStore.getState().chambers.map((c) => c.id)).toEqual([key])
  })

  test('the first owned hub is the default, and re-reads only its own index', async () => {
    const clients = enterAppMode()
    render(<NewChamberSheet onClose={() => {}} />)
    await userEvent.type(screen.getByLabelText('Name'), 'gamma')
    await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))

    expect(clients.get(alpha.id)!.createChamber).toHaveBeenCalled()
    await waitFor(() => expect(clients.get(alpha.id)!.listChambers).toHaveBeenCalledTimes(1))
    expect(clients.get(beta.id)!.listChambers).not.toHaveBeenCalled()
  })

  test('one owned hub asks no question', async () => {
    const clients = enterAppMode([alpha, beta], { [alpha.id]: 'invite', [beta.id]: 'owner' })
    render(<NewChamberSheet onClose={() => {}} />)
    expect(screen.queryByRole('combobox', { name: 'Hub' })).toBeNull()
    await userEvent.type(screen.getByLabelText('Name'), 'gamma')
    await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))
    expect(clients.get(beta.id)!.createChamber).toHaveBeenCalled()
  })
})

test('a launch failure opens the created chamber with a persistent warning', async () => {
  const hub = useAppStore.getState().client as HubClient
  vi.mocked(hub.createChamber).mockResolvedValue({
    id: 'cham-new',
    started: false,
    start_error: "Agent command 'missing' not found",
  })
  render(<NewChamberSheet onClose={() => {}} />)
  await userEvent.type(screen.getByLabelText('Name'), 'gamma')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))

  await waitFor(() => {
    expect(useAppStore.getState().view).toEqual({
      name: 'conversation',
      chamberId: 'cham-new',
    })
  })
  expect(useAppStore.getState().accessNotice).toContain('created but could not start')
  expect(useAppStore.getState().accessNotice).toContain("Agent command 'missing' not found")
})

test('server-advertised worker profiles show display names and submit the profile id', async () => {
  const hub = useAppStore.getState().client as HubClient
  vi.mocked(hub.hostConfig).mockResolvedValue({
    default_agent: 'profile:codex-fast',
    worker_agents: [
      { id: 'profile:codex-fast', name: 'Codex (GPT-5.5)', runner: 'codex', default: true, configured: true },
      { id: 'profile:pi-deep', name: 'Pi Deep', runner: 'pi', default: false, configured: true },
    ],
  })
  render(<NewChamberSheet onClose={() => {}} />)

  const select = screen.getByRole('combobox', { name: 'Agent' })
  await waitFor(() => expect(select).toHaveValue('profile:codex-fast'))
  expect(screen.getByRole('option', { name: 'Codex (GPT-5.5)' })).toHaveValue('profile:codex-fast')
  expect(screen.getByRole('option', { name: 'Pi Deep' })).toHaveValue('profile:pi-deep')

  await userEvent.selectOptions(select, 'profile:pi-deep')
  await userEvent.type(screen.getByLabelText('Name'), 'gamma')
  await userEvent.click(screen.getByRole('button', { name: 'Create and start' }))

  expect(hub.createChamber).toHaveBeenCalledWith({
    name: 'gamma',
    start: true,
    agent: 'profile:pi-deep',
  })
})

test('invalid worker profile catalog shows the sanitized server error', async () => {
  const hub = useAppStore.getState().client as HubClient
  vi.mocked(hub.hostConfig).mockResolvedValue({
    default_agent: 'pi',
    worker_agents: [],
    worker_agents_error: 'invalid TOML syntax or field type in cryohub-agents.toml near line 4',
  })
  render(<NewChamberSheet onClose={() => {}} />)

  expect(await screen.findByRole('alert')).toHaveTextContent('cryohub-agents.toml near line 4')
})
