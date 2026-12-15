import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { AddHubView, REJECTED_TOKEN_ERROR } from './AddHubView'
import { bootApp, HUB_LOAD_ERROR, setAppRuntime, type AppRuntime } from '../lib/appBoot'
import { makeTauriRuntime } from '../lib/tauriRuntime'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { useAppStore, resetAppStore } from '../store/appStore'

/** The shell's `invoke`, faked at the one seam the console has on it. Every
 * test in this file gets it; only the app-mode ones (which also stub
 * `__TAURI_INTERNALS__`) can reach it, and that is the point of half of them. */
const invoke = vi.hoisted(() => vi.fn())
vi.mock('../lib/tauri', () => ({
  tauriInvoke: invoke,
  tauriFetch: vi.fn(),
  tauriLoadStore: vi.fn(),
}))

const TOKEN = 'ef'.repeat(16)
const FINGERPRINT = '7e3d1274fb15f9bc2c2ac74425a03e1926d8069e9182f2e6efc743ca7705c19d'

/** Inside the shell: `isTauri()` is true, so the https path probes first. */
function enterAppShell() {
  vi.stubGlobal('__TAURI_INTERNALS__', {})
}

/** The app has already booted (empty hub list) — which is exactly when the
 * Add Hub screen is what the window shows. */
async function boot(fetchMock: typeof fetch): Promise<MemoryHubsBackend> {
  const backend = new MemoryHubsBackend()
  const rt: AppRuntime = { backend, transportFor: () => fetchMock }
  setAppRuntime(rt)
  await bootApp(rt)
  return backend
}

function whoamiMock(who: unknown, status = 200) {
  return vi.fn(async () => new Response(JSON.stringify(who), { status })) as unknown as typeof fetch
}

/** A `pinned_fetch` answer in the shape the command returns. */
function pinnedAnswer(who: unknown, status = 200) {
  return { status, headers: [], body_b64: btoa(JSON.stringify(who)) }
}

/**
 * Boot with the transport the app itself builds, not a stand-in: a pinned hub
 * goes through `pinned_fetch` and every other hub through the plugin fetch,
 * because `makeTauriRuntime` is what decides. That is the point — a test that
 * handed the pinned account an ordinary fetch could not tell the two apart.
 * `answer` is what the shell replies to `pinned_fetch` with.
 */
async function bootPinned(
  answer: () => unknown = () => pinnedAnswer({ role: 'owner', name: 'Jin' }),
): Promise<MemoryHubsBackend> {
  enterAppShell()
  const backend = new MemoryHubsBackend()
  const rt: AppRuntime = { backend, transportFor: makeTauriRuntime().transportFor }
  setAppRuntime(rt)
  await bootApp(rt)
  invoke.mockImplementation(async (cmd: string) => {
    if (cmd === 'probe_hub') return { https_valid: false, fingerprint: FINGERPRINT }
    if (cmd === 'pinned_fetch') return answer()
    throw new Error(`unexpected command: ${cmd}`)
  })
  return backend
}

/** The requests the shell was actually asked to make over the pinned client. */
function pinnedRequests(): { url: string; headers: [string, string][]; sha256: string }[] {
  return invoke.mock.calls
    .filter(([cmd]) => cmd === 'pinned_fetch')
    .map(([, args]) => args.req as { url: string; headers: [string, string][]; sha256: string })
}

beforeEach(() => {
  resetAppStore()
  localStorage.clear()
  invoke.mockReset()
})

afterEach(() => vi.unstubAllGlobals())

test('a hub URL and a token are enough to add a hub', async () => {
  const fetchMock = whoamiMock({ role: 'owner', name: 'Jin', hub_version: '0.4.0' })
  const backend = await boot(fetchMock)
  const onAdded = vi.fn()
  render(<AddHubView onAdded={onAdded} />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'https://hub.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  const [hub] = useAppStore.getState().hubs
  expect(hub.url).toBe('https://hub.example')
  expect(hub.token).toBe(TOKEN)
  expect(hub.name).toBe('Jin')
  expect(hub.role).toBe('owner')
  expect(hub.trust).toEqual({ kind: 'https' })
  expect(onAdded).toHaveBeenCalledOnce()
  // Persisted, not just in memory: the list is the app's account file.
  expect(await backend.load()).toHaveLength(1)
  expect(fetchMock).toHaveBeenCalledWith(
    'https://hub.example/api/whoami',
    expect.objectContaining({
      headers: expect.objectContaining({ Authorization: `Bearer ${TOKEN}` }),
    }),
  )
})

test('an optional label names the hub in place of its host', async () => {
  await boot(whoamiMock({ role: 'invite', name: 'guest' }))
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'https://hub.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.type(screen.getByLabelText(/label/i), 'Lab box')
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))
  await waitFor(() => expect(useAppStore.getState().hubs[0]?.label).toBe('Lab box'))
})

test('a plain-http hub is added only after the risk is acknowledged', async () => {
  await boot(whoamiMock({ role: 'owner', name: 'Jin' }))
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'http://hub.local:8765')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  expect(screen.getByRole('button', { name: /add chamber/i })).toBeDisabled()

  await userEvent.click(
    screen.getByRole('checkbox', { name: /traffic to this hub is unencrypted/i }),
  )
  const submit = screen.getByRole('button', { name: /add chamber/i })
  expect(submit).toBeEnabled()
  await userEvent.click(submit)

  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  expect(useAppStore.getState().hubs[0].trust).toEqual({ kind: 'plain-http' })
})

test('a single-slash http address is still plain HTTP, warning and all', async () => {
  // `http:/hub.local` is a valid URL that reaches the hub in the clear. Judging
  // the scheme by the raw text would wave it through as HTTPS and store that.
  await boot(whoamiMock({ role: 'owner', name: 'Jin' }))
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'http:/hub.local')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  expect(screen.getByRole('button', { name: /add chamber/i })).toBeDisabled()

  await userEvent.click(
    screen.getByRole('checkbox', { name: /traffic to this hub is unencrypted/i }),
  )
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  expect(useAppStore.getState().hubs[0].trust).toEqual({ kind: 'plain-http' })
  expect(useAppStore.getState().hubs[0].url).toBe('http://hub.local')
})

test('an address with a scheme the app cannot speak is refused in plain words', async () => {
  const fetchMock = whoamiMock({ role: 'owner' })
  await boot(fetchMock)
  render(<AddHubView />)
  // Parses fine — as scheme `hub.local:`. The refusal must not be the internal
  // "Hub URLs must be http or https, got …".
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'hub.local:8765')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  expect(await screen.findByRole('alert')).toHaveTextContent(
    'Enter an http:// or https:// hub address.',
  )
  expect(useAppStore.getState().hubs).toEqual([])
  expect(fetchMock).not.toHaveBeenCalled()
})

test('changing the address asks for the acknowledgement again', async () => {
  await boot(whoamiMock({ role: 'owner', name: 'Jin' }))
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'http://hub.local:8765')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(
    screen.getByRole('checkbox', { name: /traffic to this hub is unencrypted/i }),
  )
  // The box was ticked for one host; it cannot carry over to another.
  await userEvent.type(screen.getByLabelText(/hub address/i), '9')
  expect(screen.getByRole('button', { name: /add chamber/i })).toBeDisabled()
})

test('a rejected token is said in the hub’s own terms and adds nothing', async () => {
  await boot(whoamiMock('', 401))
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'https://hub.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  expect(await screen.findByRole('alert')).toHaveTextContent('The hub rejected this token')
  expect(useAppStore.getState().hubs).toEqual([])
})

test('a rejected candidate does not mark the saved hub with that URL offline', async () => {
  await boot(whoamiMock('', 401))
  const saved = makeHubAccount({
    url: 'https://hub.example',
    token: 'ab'.repeat(16),
    trust: { kind: 'https' },
  })
  await useAppStore.getState().addHub(saved)
  useAppStore.getState().setConnectionForHub(saved.id, 'live')

  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), saved.url)
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  expect(await screen.findByRole('alert')).toHaveTextContent(REJECTED_TOKEN_ERROR)
  expect(useAppStore.getState().connectionByHub[saved.id]).toBe('live')
  expect(useAppStore.getState().authFailedHubs).not.toContain(saved.id)
})

test('an unreachable hub shows what went wrong and adds nothing', async () => {
  const failing = vi.fn(async () => {
    throw new TypeError('Failed to fetch')
  }) as unknown as typeof fetch
  await boot(failing)
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'https://hub.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  expect(await screen.findByRole('alert')).toHaveTextContent(/Failed to fetch/)
  expect(useAppStore.getState().hubs).toEqual([])
})

test('a boot that could not read the saved hubs offers Retry and blocks accidental overwrite', async () => {
  const backend = new MemoryHubsBackend()
  const loadSpy = vi.spyOn(backend, 'load').mockRejectedValueOnce(new Error('store unavailable'))
  const rt: AppRuntime = { backend, transportFor: () => whoamiMock({ role: 'owner' }) }
  setAppRuntime(rt)
  await bootApp(rt)
  render(<AddHubView />)
  // Otherwise the screen is indistinguishable from a first run, and adding a
  // hub here would overwrite a list that is still on disk.
  expect(screen.getByRole('alert')).toHaveTextContent(HUB_LOAD_ERROR)
  expect(screen.getByRole('button', { name: /retry unlocking saved hubs/i })).toBeInTheDocument()

  await userEvent.type(screen.getByLabelText(/hub address/i), 'https://hub.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  // Submit stays disabled until the user explicitly confirms replacing saved hubs.
  expect(screen.getByRole('button', { name: /add chamber/i })).toBeDisabled()

  // Clicking Retry calls backend.load() again and clears the error on recovery.
  loadSpy.mockResolvedValueOnce([])
  await userEvent.click(screen.getByRole('button', { name: /retry unlocking saved hubs/i }))
  await waitFor(() => expect(useAppStore.getState().hubLoadFailed).toBe(false))
  expect(screen.getByRole('button', { name: /add chamber/i })).toBeEnabled()
})

test('a pasted invite link fills in the address and the token', async () => {
  await boot(whoamiMock({ role: 'invite', name: 'guest' }))
  render(<AddHubView />)
  const link = 'http://hub.local:8765/#invite=' + 'a'.repeat(32)
  await userEvent.type(await screen.findByLabelText(/invite link/i), link)
  expect(screen.getByLabelText(/hub address/i)).toHaveValue('http://hub.local:8765')
  expect(screen.getByLabelText(/access token/i)).toHaveValue('a'.repeat(32))
})

test('a hub address that is not a URL is refused before anything is asked of it', async () => {
  const fetchMock = whoamiMock({ role: 'owner' })
  await boot(fetchMock)
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'hub.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))
  expect(await screen.findByRole('alert')).toBeInTheDocument()
  expect(useAppStore.getState().hubs).toEqual([])
  expect(fetchMock).not.toHaveBeenCalled()
})

/** Fill in the form and press Add chamber. */
async function addHub(url: string) {
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), url)
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))
}

test('a certificate the system does not trust is offered for pinning, not silently taken', async () => {
  const backend = await bootPinned()
  await addHub('https://hub.example')

  const sheet = await screen.findByRole('dialog', { name: /certificate/i })
  // Grouped as `openssl x509 -fingerprint -sha256` prints it, so the two can be
  // read against each other character by character.
  expect(sheet).toHaveTextContent('7E:3D:12:74:FB:15:F9:BC')
  // Nothing is stored, and the hub has not been spoken to, until the user says
  // this is the certificate the operator read out.
  expect(useAppStore.getState().hubs).toEqual([])
  expect(pinnedRequests()).toEqual([])

  await userEvent.click(screen.getByRole('button', { name: /add chamber anyway/i }))
  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  const [hub] = useAppStore.getState().hubs
  expect(hub.trust).toEqual({ kind: 'pinned', sha256: FINGERPRINT })
  expect(hub.url).toBe('https://hub.example')
  // Answered by the hub, over the pinned certificate — not the defaults a
  // record gets when nobody asked.
  expect(hub.role).toBe('owner')
  expect(hub.name).toBe('Jin')
  expect(await backend.load()).toHaveLength(1)
  expect(invoke).toHaveBeenCalledWith('probe_hub', { url: 'https://hub.example' })
  // And it is the *pinned* client that carried the token: this hub's
  // certificate is one the system trust store refuses, so the plugin fetch
  // could not have reached it at all.
  expect(pinnedRequests()).toEqual([
    expect.objectContaining({
      url: 'https://hub.example/api/whoami',
      sha256: FINGERPRINT,
      headers: expect.arrayContaining([['Authorization', `Bearer ${TOKEN}`]]),
    }),
  ])
})

test('a pinned hub that rejects the token adds nothing', async () => {
  await bootPinned(() => pinnedAnswer('', 401))
  await addHub('https://hub.example')
  await userEvent.click(await screen.findByRole('button', { name: /add chamber anyway/i }))

  // The fingerprint was right and the token was not: the same sentence the
  // unpinned path gives, because it is the same mistake.
  expect(await screen.findByRole('alert')).toHaveTextContent(REJECTED_TOKEN_ERROR)
  expect(useAppStore.getState().hubs).toEqual([])
})

test('a pinned hub that cannot be reached after the pin is confirmed adds nothing', async () => {
  const backend = await bootPinned(() => {
    throw new Error('This hub is presenting a different certificate than the one you pinned.')
  })
  await addHub('https://hub.example')
  await userEvent.click(await screen.findByRole('button', { name: /add chamber anyway/i }))

  // A hub that answers nothing is not a hub to store: the certificate the
  // probe saw is no promise that the address works.
  expect(await screen.findByRole('alert')).toHaveTextContent(/different certificate/)
  expect(useAppStore.getState().hubs).toEqual([])
  expect(await backend.load()).toEqual([])
})

test('the form behind an open pin sheet cannot be submitted again', async () => {
  enterAppShell()
  await boot(whoamiMock({ role: 'owner', name: 'Jin' }))
  invoke.mockResolvedValue({ https_valid: false, fingerprint: FINGERPRINT })
  await addHub('https://hub.example')
  await screen.findByRole('dialog', { name: /certificate/i })

  // The form is still in the document behind the sheet, and a keyboard user can
  // reach its button: pressing it must not probe again or stack a second
  // question on top of the one already asked.
  await userEvent.click(screen.getByRole('button', { name: 'Add chamber' }))
  expect(invoke).toHaveBeenCalledTimes(1)
  expect(screen.getAllByRole('dialog')).toHaveLength(1)
})

test('declining an untrusted certificate adds nothing', async () => {
  enterAppShell()
  const fetchMock = whoamiMock({ role: 'owner', name: 'Jin' })
  const backend = await boot(fetchMock)
  invoke.mockResolvedValue({ https_valid: false, fingerprint: FINGERPRINT })
  await addHub('https://hub.example')

  await userEvent.click(await screen.findByRole('button', { name: /^cancel$/i }))
  await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull())
  expect(useAppStore.getState().hubs).toEqual([])
  expect(await backend.load()).toEqual([])
  expect(fetchMock).not.toHaveBeenCalled()
})

test('a certificate the system trusts is added without a word about fingerprints', async () => {
  enterAppShell()
  const fetchMock = whoamiMock({ role: 'owner', name: 'Jin' })
  await boot(fetchMock)
  invoke.mockResolvedValue({ https_valid: true, fingerprint: FINGERPRINT })
  await addHub('https://hub.example')

  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  expect(useAppStore.getState().hubs[0].trust).toEqual({ kind: 'https' })
  expect(useAppStore.getState().hubs[0].role).toBe('owner')
  expect(screen.queryByRole('dialog')).toBeNull()
  expect(fetchMock).toHaveBeenCalled()
})

test('a plain-http hub is never probed — the checkbox is its whole trust decision', async () => {
  enterAppShell()
  await boot(whoamiMock({ role: 'owner', name: 'Jin' }))
  render(<AddHubView />)
  await userEvent.type(await screen.findByLabelText(/hub address/i), 'http://hub.local:8765')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(
    screen.getByRole('checkbox', { name: /traffic to this hub is unencrypted/i }),
  )
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))

  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  expect(invoke).not.toHaveBeenCalled()
})

test('in a browser the shell is never asked to probe', async () => {
  // No `__TAURI_INTERNALS__`: there is no shell to ask, and a browser cannot be
  // told which certificate it saw. A hub with a bad certificate keeps failing
  // the way it does today — as a network error on the whoami.
  const failing = vi.fn(async () => {
    throw new TypeError('Failed to fetch')
  }) as unknown as typeof fetch
  await boot(failing)
  await addHub('https://hub.example')

  expect(await screen.findByRole('alert')).toHaveTextContent(/Failed to fetch/)
  expect(invoke).not.toHaveBeenCalled()
  expect(useAppStore.getState().hubs).toEqual([])
})

test('repairMode="repin" locks origin and requires fingerprint confirmation even when https_valid is true', async () => {
  const fetchMock = whoamiMock({ role: 'owner', name: 'Jin' })
  await bootPinned()
  // Even if the replacement cert passes system trust, re-pinning MUST confirm
  // the replacement fingerprint before sending the existing bearer token.
  invoke.mockImplementation(async (cmd: string) => {
    if (cmd === 'probe_hub') return { https_valid: true, fingerprint: FINGERPRINT }
    if (cmd === 'pinned_fetch') return pinnedAnswer({ role: 'owner', name: 'Jin' })
    throw new Error(`unexpected command: ${cmd}`)
  })

  render(
    <AddHubView
      repairMode="repin"
      initialUrl="https://hub.example"
      initialToken={TOKEN}
      initialLabel="Lab"
    />,
  )
  const addressInput = screen.getByLabelText(/hub address/i)
  expect(addressInput).toHaveAttribute('readonly')
  expect(screen.queryByLabelText(/access token/i)).toBeNull()

  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))
  const sheet = await screen.findByRole('dialog', { name: /certificate/i })
  expect(sheet).toHaveTextContent('7E:3D:12:74:FB:15:F9:BC')
  expect(fetchMock).not.toHaveBeenCalled()
  expect(pinnedRequests()).toEqual([])

  await userEvent.click(screen.getByRole('button', { name: /add chamber anyway/i }))
  await waitFor(() => expect(useAppStore.getState().hubs).toHaveLength(1))
  expect(useAppStore.getState().hubs[0].trust).toEqual({ kind: 'pinned', sha256: FINGERPRINT })
})

test('repairMode="token" locks origin and rejects invite links for another host', async () => {
  await boot(whoamiMock({ role: 'owner', name: 'Jin' }))
  render(
    <AddHubView
      repairMode="token"
      initialUrl="https://hub.example"
      initialLabel="Lab"
    />,
  )
  expect(screen.getByLabelText(/hub address/i)).toHaveAttribute('readonly')
  const wrongHostLink = 'https://evil.example/#invite=' + 'b'.repeat(32)
  await userEvent.type(screen.getByLabelText(/invite link/i), wrongHostLink)
  expect(await screen.findByRole('alert')).toHaveTextContent(/locked to https:\/\/hub\.example/i)
  expect(screen.getByLabelText(/hub address/i)).toHaveValue('https://hub.example')
})

test('onAdded still fires when adding the first hub unmounts AddHubView', async () => {
  await boot(whoamiMock({ role: 'owner', name: 'First' }))
  const onAdded = vi.fn()
  function Wrapper() {
    const hubs = useAppStore((s) => s.hubs)
    if (hubs.length > 0) return <p>Loaded</p>
    return <AddHubView onAdded={onAdded} />
  }
  render(<Wrapper />)
  await userEvent.type(screen.getByLabelText(/hub address/i), 'https://first-launch.example')
  await userEvent.type(screen.getByLabelText(/access token/i), TOKEN)
  await userEvent.click(screen.getByRole('button', { name: /add chamber/i }))
  expect(await screen.findByText('Loaded')).toBeInTheDocument()
  await waitFor(() => expect(onAdded).toHaveBeenCalledTimes(1))
})
