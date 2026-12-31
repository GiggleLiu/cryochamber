import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { SettingsSheet, feedbackUrl } from './SettingsSheet'
import { HubClient } from '../api/hubClient'
import { ApiError } from '../api/types'
import { useAppStore, resetAppStore, type Connection } from '../store/appStore'
import { makeHubAccount, MemoryHubsBackend, type HubAccount } from '../store/hubs'
import type { Chamber, Credentials } from '../api/types'
import { parseInviteLink } from '../lib/appBoot'

const chamber = (id: string, name = id) => ({
  id,
  name,
  running: true,
  agentRunning: false,
  nextWakeDisplay: null,
  completed: false,
  archived: false,
  hasOpenQuestion: false,
})

beforeEach(() => {
  resetAppStore()
  useAppStore.setState({
    creds: { token: 'k', name: 'me@b.c', role: 'owner' },
    settingsOpen: true,
    chambers: [chamber('cham-a', 'alpha'), chamber('cham-b', 'beta')],
  })
})

test('names the token, what it can do, and which hub it opens', () => {
  useAppStore.setState({ hubRole: 'invite' })
  render(<SettingsSheet />)
  expect(screen.getByText(/me@b\.c/)).toBeInTheDocument()
  expect(screen.getByText('Collaborator')).toBeInTheDocument()
  // The console is served by the hub it talks to, so the origin is the only
  // honest answer to "where am I signed in".
  expect(screen.getByText(window.location.origin)).toBeInTheDocument()
})

test('the version line reports the hub, not the bundle', () => {
  useAppStore.setState({ hubVersion: '1.2.3' })
  render(<SettingsSheet />)
  expect(screen.getByText('cryohub v1.2.3')).toBeInTheDocument()
})

test('before whoami answers, the version line still names the hub', () => {
  render(<SettingsSheet />)
  expect(screen.getByText('cryohub')).toBeInTheDocument()
})

test('an owner is named as one', () => {
  useAppStore.setState({ hubRole: 'owner' })
  render(<SettingsSheet />)
  expect(screen.getByText('Owner')).toBeInTheDocument()
})

test('the per-project hide switches are gone for good', () => {
  // A guest must be able to find their only chamber.
  useAppStore.setState({ hubRole: 'invite' })
  render(<SettingsSheet />)
  expect(screen.queryByRole('checkbox', { name: 'alpha' })).toBeNull()
  expect(screen.queryByRole('checkbox', { name: 'beta' })).toBeNull()
})

test('guest and owner get the same sheet, minus the owner-only fold', () => {
  useAppStore.setState({ hubRole: 'invite' })
  const { unmount } = render(<SettingsSheet />)
  expect(screen.getByText('Appearance')).toBeInTheDocument()
  expect(screen.getByRole('button', { name: /log out/i })).toBeInTheDocument()
  expect(screen.queryByText('Chambers')).toBeNull()
  unmount()
  useAppStore.setState({ hubRole: 'owner' })
  render(<SettingsSheet />)
  expect(screen.getByText('Chambers')).toBeInTheDocument()
})

test('escape closes it, like every other sheet', async () => {
  render(<SettingsSheet />)
  await userEvent.keyboard('{Escape}')
  expect(useAppStore.getState().settingsOpen).toBe(false)
})

test('close button dismisses the sheet', async () => {
  render(<SettingsSheet />)
  await userEvent.click(screen.getByRole('button', { name: /close/i }))
  expect(useAppStore.getState().settingsOpen).toBe(false)
})

test('log out asks for confirmation before clearing credentials', async () => {
  render(<SettingsSheet />)
  await userEvent.click(screen.getByRole('button', { name: /^log out$/i }))
  expect(useAppStore.getState().creds).not.toBeNull()
  await userEvent.click(screen.getByRole('button', { name: /cancel/i }))
  expect(useAppStore.getState().creds).not.toBeNull()

  await userEvent.click(screen.getByRole('button', { name: /^log out$/i }))
  await userEvent.click(screen.getByRole('button', { name: /confirm log out/i }))
  expect(useAppStore.getState().creds).toBeNull()
})

describe('appearance', () => {
  afterEach(() => {
    localStorage.removeItem('agent-console.theme')
    delete document.documentElement.dataset.theme
  })

  test('choosing Dark stamps the root and persists the choice', async () => {
    render(<SettingsSheet />)
    await userEvent.click(screen.getByRole('radio', { name: /dark/i }))
    expect(document.documentElement.dataset.theme).toBe('dark')
    expect(localStorage.getItem('agent-console.theme')).toBe('dark')
  })

  test('choosing System clears both so the OS decides', async () => {
    render(<SettingsSheet />)
    await userEvent.click(screen.getByRole('radio', { name: /dark/i }))
    await userEvent.click(screen.getByRole('radio', { name: /system/i }))
    expect(document.documentElement.dataset.theme).toBeUndefined()
    expect(localStorage.getItem('agent-console.theme')).toBeNull()
  })

  test('the stored choice is the one shown as selected', () => {
    localStorage.setItem('agent-console.theme', 'light')
    render(<SettingsSheet />)
    expect(screen.getByRole('radio', { name: /light/i })).toBeChecked()
  })
})

describe('owner-only rows', () => {
  function ownerHub() {
    const client = new HubClient({ token: 'k', fetch: vi.fn() })
    vi.spyOn(client, 'refreshIndex').mockResolvedValue(undefined)
    vi.spyOn(client, 'listChambers').mockResolvedValue([chamber('cham-c', 'gamma')])
    return client
  }

  test('the show-completed toggle flips the persisted preference', async () => {
    useAppStore.setState({ hubRole: 'owner' })
    render(<SettingsSheet />)
    const toggle = screen.getByRole('checkbox', { name: 'Show completed & archived' })
    expect(toggle).not.toBeChecked()
    await userEvent.click(toggle)
    expect(useAppStore.getState().showCompletedArchived).toBe(true)
  })

  test('clicking the hub account row opens HubSettingsSheet to copy admin link', async () => {
    const token = 'ab'.repeat(16)
    const writeText = vi.fn(async (_text: string) => {})
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(true)
    useAppStore.setState({
      creds: { token, name: 'owner', role: 'owner' },
      hubRole: 'owner',
      client: ownerHub(),
    })
    render(<SettingsSheet />)

    await userEvent.click(screen.getByRole('button', { name: /owner/i }))
    await userEvent.click(screen.getByRole('button', { name: /copy admin link/i }))

    expect(confirm).toHaveBeenCalledWith(expect.stringContaining('administer every chamber'))
    const link = vi.mocked(writeText).mock.calls[0][0]
    expect(new URL(link).search).not.toContain(token)
    expect(parseInviteLink(link)).toEqual({ url: window.location.origin, token })
    expect(await screen.findByText('Admin link copied.')).toBeInTheDocument()
    confirm.mockRestore()
  })

  test('omits Default agent, Voice model, and Advanced disclosure from hub-level Settings', () => {
    const client = ownerHub()
    useAppStore.setState({
      hubRole: 'owner',
      client,
      voiceAgents: [
        { id: 'doubao-zh', name: 'Doubao', provider: 'doubao-seed-realtime', languages: ['zh'], default: true },
        { id: 'qwen-en', name: 'Jennifer', provider: 'qwen-omni-realtime', languages: ['en'], default: false },
      ],
    })
    render(<SettingsSheet />)

    expect(screen.queryByRole('combobox', { name: 'Default agent' })).toBeNull()
    expect(screen.queryByRole('combobox', { name: /Voice (agent|model)/i })).toBeNull()
    expect(screen.queryByText('Advanced')).toBeNull()

    const showCompleted = screen.getByRole('checkbox', { name: 'Show completed & archived' })
    expect(showCompleted.closest('details')).toBeNull()
    expect(screen.getByText('Chambers')).toBeInTheDocument()
  })

  test('clicking the hub row opens Refresh chambers and re-registers', async () => {
    const client = ownerHub()
    useAppStore.setState({ hubRole: 'owner', client })
    render(<SettingsSheet />)
    await userEvent.click(screen.getByRole('button', { name: /me@b\.c/i }))
    await userEvent.click(screen.getByRole('button', { name: 'Refresh chambers' }))
    expect(client.refreshIndex).toHaveBeenCalledTimes(1)
    await waitFor(() =>
      expect(useAppStore.getState().chambers.map((c) => c.name)).toEqual(['gamma']),
    )
  })

  test('a 401 while refreshing shows no inline error — the client already signed out', async () => {
    const client = ownerHub()
    vi.mocked(client.refreshIndex).mockRejectedValue(new ApiError(401, 'HTTP 401'))
    useAppStore.setState({ hubRole: 'owner', client })
    render(<SettingsSheet />)
    await userEvent.click(screen.getByRole('button', { name: /me@b\.c/i }))
    await userEvent.click(screen.getByRole('button', { name: 'Refresh chambers' }))
    await waitFor(() => expect(client.refreshIndex).toHaveBeenCalled())
    expect(screen.queryByText(/Could not refresh/)).toBeNull()
  })

  test('a guest sees neither owner row, even inside the hub detail sheet', async () => {
    useAppStore.setState({ hubRole: 'invite' })
    render(<SettingsSheet />)
    expect(screen.queryByRole('checkbox', { name: 'Show completed & archived' })).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: /me@b\.c/i }))
    expect(screen.queryByRole('button', { name: 'Refresh chambers' })).toBeNull()
    expect(screen.queryByRole('button', { name: /copy admin link/i })).toBeNull()
  })

  test('a session whose role is unknown sees neither owner row', () => {
    render(<SettingsSheet />)
    expect(screen.queryByRole('checkbox', { name: 'Show completed & archived' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Refresh chambers' })).toBeNull()
  })
})

describe('app mode', () => {
  const alpha = makeHubAccount({
    url: 'https://a.example',
    label: 'Alpha hub',
    token: 'aa'.repeat(16),
    role: 'owner',
    trust: { kind: 'https' },
  })
  const beta = makeHubAccount({
    url: 'https://b.example',
    label: 'Beta hub',
    token: 'bb'.repeat(16),
    role: 'owner',
    trust: { kind: 'https' },
  })

  /** One HubClient per hub, wired through `initApp` so the store holds a real router over them. */
  function enterAppMode(
    hubs: HubAccount[],
    extra: {
      versionByHub?: Record<string, string | null>
      connectionByHub?: Record<string, Connection>
      authFailedHubs?: string[]
      roleByHub?: Record<string, 'owner' | 'invite'>
    } = {},
  ) {
    const clients = new Map<string, HubClient>()
    for (const h of hubs) {
      const client = new HubClient({ token: h.token, baseUrl: h.url, fetch: vi.fn() })
      vi.spyOn(client, 'refreshIndex').mockResolvedValue(undefined)
      vi.spyOn(client, 'listChambers').mockResolvedValue([chamber('cham-c', 'gamma')])
      clients.set(h.id, client)
    }
    useAppStore.getState().initApp(hubs, new MemoryHubsBackend(), (h) => clients.get(h.id)!)
    useAppStore.setState({
      creds: null,
      settingsOpen: true,
      versionByHub: extra.versionByHub ?? {},
      connectionByHub:
        extra.connectionByHub ?? Object.fromEntries(hubs.map((h) => [h.id, 'live' as Connection])),
      authFailedHubs: extra.authFailedHubs ?? [],
      ...(extra.roleByHub ? { roleByHub: extra.roleByHub } : {}),
    })
    return clients
  }

  /** The clickable Hubs row button for one hub. */
  function hubRow(label: string): HTMLElement {
    return screen.getByRole('button', { name: new RegExp(label) })
  }

  test('the hub list names every remembered hub, its address and its access', () => {
    enterAppMode([alpha, beta], { versionByHub: { [alpha.id]: '1.2.3' } })
    render(<SettingsSheet />)
    expect(hubRow('Alpha hub')).toHaveTextContent('https://a.example')
    expect(hubRow('Alpha hub')).toHaveTextContent('Owner · cryohub v1.2.3')
    expect(hubRow('Beta hub')).toHaveTextContent('https://b.example')
  })

  test('a hub that is down, and one whose token was refused, say which and expose Update token on click', async () => {
    enterAppMode([alpha, beta], {
      connectionByHub: { [alpha.id]: 'live', [beta.id]: 'offline' },
      authFailedHubs: [alpha.id],
    })
    render(<SettingsSheet />)
    expect(screen.getByText('unreachable')).toBeInTheDocument()
    expect(screen.getByText(/token revoked/)).toBeInTheDocument()
    await userEvent.click(hubRow('Alpha hub'))
    expect(screen.getByRole('button', { name: 'Update token for Alpha hub' })).toBeInTheDocument()
  })

  test('a hub whose pinned certificate changed says so and offers Re-pin inside its hub sheet', async () => {
    enterAppMode([alpha, beta], {
      connectionByHub: { [alpha.id]: 'offline', [beta.id]: 'live' },
    })
    useAppStore.setState({ pinFailedHubs: [alpha.id] })
    render(<SettingsSheet />)
    expect(hubRow('Alpha hub')).toHaveTextContent(/certificate changed/i)
    expect(hubRow('Alpha hub')).not.toHaveTextContent('unreachable')
    await userEvent.click(hubRow('Alpha hub'))
    expect(screen.getByRole('button', { name: 'Re-pin Alpha hub' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Update token for Alpha hub' })).toBeNull()
  })

  test('a hub we have not heard from yet says connecting, not unreachable', () => {
    enterAppMode([alpha, beta], {
      connectionByHub: { [alpha.id]: 'live', [beta.id]: 'connecting' },
    })
    render(<SettingsSheet />)
    expect(hubRow('Beta hub')).toHaveTextContent('connecting…')
    expect(screen.queryByText('unreachable')).toBeNull()
  })

  test('a hub older than this console warns that features may be missing', () => {
    enterAppMode([alpha, beta], {
      versionByHub: { [alpha.id]: '0.0.1', [beta.id]: '999.0.0' },
    })
    render(<SettingsSheet />)
    expect(screen.getAllByText(/hub is older/)).toHaveLength(1)
  })

  test('removing a hub asks first inside its hub sheet, and forgetting it takes its rows with it', async () => {
    enterAppMode([alpha, beta])
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(false)
    render(<SettingsSheet />)
    await userEvent.click(hubRow('Beta hub'))
    await userEvent.click(screen.getByRole('button', { name: 'Remove Beta hub' }))
    expect(confirm).toHaveBeenCalled()
    expect(useAppStore.getState().hubs.map((h) => h.id)).toEqual([alpha.id, beta.id])

    confirm.mockReturnValue(true)
    await userEvent.click(screen.getByRole('button', { name: 'Remove Beta hub' }))
    await waitFor(() => expect(useAppStore.getState().hubs.map((h) => h.id)).toEqual([alpha.id]))
    confirm.mockRestore()
  })

  test('Add hub opens the access-link form on top of the settings sheet', async () => {
    enterAppMode([alpha, beta])
    render(<SettingsSheet />)
    await userEvent.click(screen.getByRole('button', { name: 'Add hub' }))
    expect(await screen.findByRole('heading', { name: 'Add a chamber' })).toBeInTheDocument()
  })

  test('clicking a hub row opens its own settings sheet with no Hub dropdown or Advanced fold', async () => {
    const clients = enterAppMode([alpha, beta])
    render(<SettingsSheet />)
    expect(screen.queryByRole('combobox', { name: 'Hub' })).toBeNull()
    expect(screen.queryByText('Advanced')).toBeNull()

    await userEvent.click(hubRow('Beta hub'))
    await userEvent.click(screen.getByRole('button', { name: 'Refresh chambers' }))
    await waitFor(() => expect(clients.get(beta.id)!.refreshIndex).toHaveBeenCalledTimes(1))
    expect(clients.get(alpha.id)!.refreshIndex).not.toHaveBeenCalled()
  })

  test('clicking an owned hub row copies that hub admin link', async () => {
    const writeText = vi.fn(async (_text: string) => {})
    Object.defineProperty(navigator, 'clipboard', {
      configurable: true,
      value: { writeText },
    })
    const confirm = vi.spyOn(window, 'confirm').mockReturnValue(true)
    enterAppMode([alpha, beta])
    render(<SettingsSheet />)
    await userEvent.click(hubRow('Beta hub'))
    await userEvent.click(screen.getByRole('button', { name: /copy admin link/i }))

    expect(parseInviteLink(vi.mocked(writeText).mock.calls[0][0])).toEqual({
      url: beta.url,
      token: beta.token,
    })
    confirm.mockRestore()
  })

  test('clicking an invite hub row hides owner-only Refresh and Copy admin link', async () => {
    enterAppMode([alpha, beta], { roleByHub: { [alpha.id]: 'owner', [beta.id]: 'invite' } })
    render(<SettingsSheet />)
    expect(screen.getByText('Chambers')).toBeInTheDocument()
    await userEvent.click(hubRow('Beta hub'))
    expect(screen.queryByRole('button', { name: 'Refresh chambers' })).toBeNull()
    expect(screen.queryByRole('button', { name: /copy admin link/i })).toBeNull()
  })

  test('a token that owns nothing sees no owner section at all', () => {
    enterAppMode([alpha, beta], {
      roleByHub: { [alpha.id]: 'invite', [beta.id]: 'invite' },
    })
    render(<SettingsSheet />)
    expect(screen.queryByText('Chambers')).toBeNull()
    // Hub management is not an owner control: a guest still manages their app.
    expect(screen.getByText('Hubs')).toBeInTheDocument()
  })
})

test('a refresh that finishes after logout does not touch the next session', async () => {
  const creds: Credentials = { token: 'k', name: 'me@b.c', role: 'owner' }
  const hub = new HubClient({ token: creds.token, fetch: vi.fn() })
  vi.spyOn(hub, 'refreshIndex').mockResolvedValue(undefined)
  let resolveIndex!: (v: Chamber[]) => void
  vi.spyOn(hub, 'listChambers').mockReturnValue(new Promise((r) => { resolveIndex = r }))
  useAppStore.setState({ hubRole: 'owner', client: hub, creds })
  render(<SettingsSheet />)
  await userEvent.click(screen.getByRole('button', { name: /me@b\.c/i }))
  await userEvent.click(screen.getByRole('button', { name: 'Refresh chambers' }))
  // Sign out and back in as another token while the register is in flight.
  useAppStore.getState().logout()
  const other = new HubClient({ token: 'other-token', fetch: vi.fn() })
  useAppStore.setState({ client: other, creds: { ...creds, token: 'other-token' }, hubRole: 'owner' })
  resolveIndex([chamber('cham-stale', 'stale-list')])
  await new Promise((r) => setTimeout(r, 10))
  expect(useAppStore.getState().chambers).toEqual([])
  expect(useAppStore.getState().creds?.token).toBe('other-token')
})

describe('Send feedback link', () => {
  test('points to GitHub issues with safe surface and version info', () => {
    useAppStore.setState({
      creds: { token: 'secret-token-123', name: 'alice@example.com', role: 'invite' },
      hubRole: 'invite',
      hubVersion: '0.3.0',
    })
    render(<SettingsSheet />)
    const link = screen.getByRole('link', { name: /Send feedback/i })
    expect(link).toHaveAttribute('target', '_blank')
    expect(link).toHaveAttribute('rel', 'noopener noreferrer')
    const href = link.getAttribute('href') ?? ''
    expect(href).toMatch(/^https:\/\/github\.com\/GiggleLiu\/cryochamber\/issues\/new\?/)
    const body = new URL(href).searchParams.get('body') ?? ''
    expect(body).toContain('cryohub web v0.3.0')
    expect(body).not.toContain('secret-token-123')
    expect(body).not.toContain('alice@example.com')
    expect(body).not.toContain(window.location.origin)
  })

  test('formats app mode version cleanly', () => {
    const url = new URL(feedbackUrl({ app: true, consoleVersion: '0.3.0', hubVersion: '0.2.8' }))
    expect(url.searchParams.get('body')).toContain('Cryochamber app v0.3.0')
  })
})

describe('macOS native background call ringing', () => {
  const originalUa = navigator.userAgent

  afterEach(() => {
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__
    Object.defineProperty(navigator, 'userAgent', { value: originalUa, configurable: true })
    localStorage.removeItem('agent-console.android-bg-ring')
  })

  test('enables menu bar background ring and triggers test ring on macOS Tauri', async () => {
    ;(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    Object.defineProperty(navigator, 'userAgent', {
      value: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15',
      configurable: true,
    })
    let bgActive = false
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'configure_background_monitor') {
        bgActive = Boolean(args?.enabled)
        return {
          supported: true,
          active: bgActive,
          configuredHubs: bgActive ? 1 : 0,
          excludedHubs: [],
          fgsRunning: bgActive,
          notificationsEnabled: true,
          callChannelEnabled: true,
          fullScreenAllowed: true,
        }
      }
      if (cmd === 'get_background_monitor_status') {
        return {
          supported: true,
          active: bgActive,
          configuredHubs: bgActive ? 1 : 0,
          excludedHubs: [],
          fgsRunning: bgActive,
          notificationsEnabled: true,
          callChannelEnabled: true,
          fullScreenAllowed: true,
        }
      }
      if (cmd === 'trigger_test_ring_notification') return null
      return null
    })
    ;(window as unknown as { __TAURI__?: unknown }).__TAURI__ = { core: { invoke } }

    const hub = makeHubAccount({
      url: 'https://hub.example',
      token: 'owner-tok',
      role: 'owner',
      label: 'Mac Hub',
      trust: { kind: 'https' },
    })
    useAppStore.getState().initApp([hub], new MemoryHubsBackend(), () => new HubClient({ token: hub.token, fetch: vi.fn() }))
    useAppStore.setState({
      settingsOpen: true,
      roleByHub: { [hub.id]: 'owner' },
    })

    render(<SettingsSheet />)
    const toggle = screen.getByRole('checkbox', { name: 'Background call ring' })
    expect(toggle).not.toBeChecked()

    await userEvent.click(toggle)
    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith(
        'configure_background_monitor',
        expect.objectContaining({
          enabled: true,
          targets: [
            expect.objectContaining({
              hub_id: hub.id,
              base_url: 'https://hub.example',
              token: 'owner-tok',
            }),
          ],
        }),
      )
    })
    expect(
      await screen.findByText(/Cryochamber stays in the menu bar and rings when an agent calls/),
    ).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: /Open Android notification settings/i })).toBeNull()

    await userEvent.click(screen.getByRole('button', { name: /Send test ring/i }))
    await waitFor(() => {
      expect(invoke).toHaveBeenCalledWith('trigger_test_ring_notification', undefined)
    })

    // Disabling updates reactive bgRingPref immediately so foregrounding
    // never silently re-enables native monitoring.
    await userEvent.click(toggle)
    await waitFor(() => {
      expect(useAppStore.getState().bgRingPref).toBe(false)
    })
  })
})
