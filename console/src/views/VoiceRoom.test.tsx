import { act, render, screen, waitFor, within } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { vi } from 'vitest'
import { ConversationView } from './ConversationView'
import { CallOverlay } from './CallOverlay'
import { IncomingCallOverlay } from './IncomingCallOverlay'
import { ProjectsView } from './ProjectsView'
import { SettingsTab } from './controls/SettingsTab'
import { Sheet } from '../components/Sheet'
import {
  AudioActivationRequiredError,
  buildVoiceWsUrl,
  discardPrewarmedVoiceAudio,
  microphoneUnavailableReason,
  prewarmVoiceAudio,
  VoiceSession,
} from '../lib/voiceSession'
import { enableWebPush, getActiveWebPushSubscription } from '../lib/webPush'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { HubClient, type ChamberStatus } from '../api/hubClient'
import { useAppStore, resetAppStore } from '../store/appStore'
import { ApiError, type Chamber, type ChamberMessage, type Credentials } from '../api/types'

vi.mock('qrcode', () => ({ default: { toCanvas: vi.fn(async () => {}) } }))

const ownerCreds: Credentials = { token: 'k', name: 'Owner', role: 'owner' }
const visitorCreds: Credentials = { token: 'v', name: 'Friend', role: 'invite' }

function makeChamber(extra: Partial<Chamber> = {}): Chamber {
  return {
    id: 'cham-a',
    name: 'alpha',
    running: true,
    agentRunning: false,
    nextWakeDisplay: 'in 1 h',
    completed: false,
    archived: false,
    hasOpenQuestion: false,
    ...extra,
  }
}

function makeCallSummary(overrides: Partial<ChamberMessage> = {}): ChamberMessage {
  return {
    id: 'outbox/20261213-call.md',
    chamberId: 'cham-a',
    direction: 'outbox',
    sender: 'voice-call',
    subject: 'Voice call summary — Friend (2m 15s)',
    body: 'Discussed the gateway architecture and WebSocket audio framing.',
    timestamp: '2026-12-13T12:00:00',
    session: null,
    isQuestion: false,
    kind: 'call_summary',
    callMeta: {
      call_id: 'call-123',
      caller: 'Friend',
      duration_secs: 135,
      transcript: 'calls/20261213_Friend_call-123.md',
    },
    ...overrides,
  }
}

function fakeClient(overrides: Partial<Record<keyof HubClient, unknown>> = {}) {
  return {
    getMessages: vi.fn(async () => [makeCallSummary()]),
    sendMessage: vi.fn(async () => ({ id: 'inbox/1.md' })),
    fetchBlob: vi.fn(async () => new Blob(['x'])),
    fetchBlobFor: vi.fn(async () => new Blob(['x'])),
    fetchTextFor: vi.fn(async () => '# Call Transcript\n\n**Friend**: How does routing work?'),
    setProjectDirs: vi.fn(async (_id: string, dirs: string[]) => dirs),
    ...overrides,
  } as unknown as HubClient
}

beforeEach(() => {
  localStorage.clear()
  resetAppStore()
})

describe('Voice Room access tiers', () => {
  test('a Discuss visitor sees the dedicated Voice + Feedback room and never fetches internal dev messages', async () => {
    const client = fakeClient({
      submitFeedback: vi.fn(async () => ({ id: 'fb-1', author: 'Friend', text: 'Great demo!', created_at: '2026-12-22T00:00:00', status: 'open', source: 'text' })),
    })
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)

    // Never fetches internal dev chat messages and never shows dev chat composer / asleep banner.
    expect(client.getMessages).not.toHaveBeenCalled()
    expect(screen.queryByText(/Discussed the gateway architecture/)).toBeNull()
    expect(screen.queryByLabelText('Message')).toBeNull()
    expect(screen.queryByText(/asleep/i)).toBeNull()

    // Unified voice-first Call pill starts a voice call; switching to keyboard sends private feedback.
    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    await userEvent.click(callBtn)
    expect(useAppStore.getState().activeCallChamberId).toBe('cham-a')

    // Switch to keyboard in the same dock to send private feedback (no file upload button).
    expect(screen.queryByRole('button', { name: 'Attach file' })).toBeNull()
    await userEvent.click(screen.getByRole('button', { name: 'Switch to keyboard' }))
    const fbInput = screen.getByLabelText('Leave feedback for the owner')
    await userEvent.type(fbInput, 'Great demo!')
    await userEvent.click(screen.getByRole('button', { name: 'Send feedback' }))
    expect(client.submitFeedback).toHaveBeenCalledWith('cham-a', 'Great demo!')
    expect(await screen.findByText('Feedback sent for the owner to review.')).toBeInTheDocument()
    expect(screen.getByText('Great demo!')).toBeInTheDocument()
  })

  test('a Discuss visitor keeps the same Call UI and sees a warning when tapping Call if voice is unavailable', async () => {
    const client = fakeClient()
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      voiceEnabled: false,
      client,
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)

    expect(client.getMessages).not.toHaveBeenCalled()
    expect(screen.queryByLabelText('Message')).toBeNull()
    expect(screen.getByText('Voice unavailable')).toBeInTheDocument()
    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    expect(callBtn).toBeEnabled()
    expect(screen.queryByRole('alert')).toBeNull()

    await userEvent.click(callBtn)
    expect(useAppStore.getState().activeCallChamberId).toBeNull()
    expect(screen.getByRole('alert')).toHaveTextContent(/voice agent is not available/i)

    await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }))
    expect(screen.queryByRole('alert')).toBeNull()
  })

  test('an Owner keeps the voice-first dock when voice is unavailable and gets a warning on tapping Call', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: false,
      client: fakeClient(),
      chambers: [makeChamber({ agentRunning: false })],
    })
    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')

    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    expect(callBtn).toBeEnabled()
    expect(screen.getByRole('button', { name: 'Switch to keyboard' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Attach file' })).toBeInTheDocument()
    expect(screen.queryByText('Voice ready 24/7')).toBeNull()

    await userEvent.click(callBtn)
    expect(useAppStore.getState().activeCallChamberId).toBeNull()
    expect(screen.getByRole('alert')).toHaveTextContent(/voice agent is not available/i)

    // Switching to keyboard clears the warning cleanly and opens the text composer.
    await userEvent.click(screen.getByRole('button', { name: 'Switch to keyboard' }))
    expect(screen.queryByRole('alert')).toBeNull()
    expect(screen.getByRole('textbox')).toBeInTheDocument()
  })

  test('an Owner with voice enabled gets a single WeChat-style Call/Keyboard dock with upload always visible', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client: fakeClient(),
      chambers: [makeChamber({ agentRunning: false })],
    })
    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')

    // Voice-first default: ONE Call pill (concise "Call" text), Keyboard toggle on left, Attach file on right, NO topbar call button.
    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    expect(callBtn).toHaveTextContent(/^Call$/)
    expect(screen.getByRole('button', { name: 'Switch to keyboard' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Attach file' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Call project agent' })).toBeNull()
    expect(screen.getByText('Voice ready 24/7')).toBeInTheDocument()
    expect(screen.queryByRole('textbox')).toBeNull()
    expect(screen.queryByText(/Agent is asleep/)).toBeNull()

    // Switching to keyboard reveals the text composer, Switch to voice, Attach file, and Send
    // (with no misleading "asleep" delay banner on a running chamber).
    await userEvent.click(screen.getByRole('button', { name: 'Switch to keyboard' }))
    expect(screen.getByRole('textbox')).toBeInTheDocument()
    expect(document.activeElement).toBe(screen.getByRole('textbox'))
    expect(screen.getByRole('button', { name: 'Switch to voice' })).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Attach file' })).toBeInTheDocument()
    expect(screen.queryByText(/Agent is asleep/)).toBeNull()
    expect(screen.queryByRole('button', { name: 'Call alpha' })).toBeNull()

    // Switching back to voice returns cleanly to the Call bar and restores focus to the mode toggle.
    await userEvent.click(screen.getByRole('button', { name: 'Switch to voice' }))
    expect(screen.queryByRole('textbox')).toBeNull()
    expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Switch to keyboard' }))

    // Tapping Call starts the voice call immediately.
    await userEvent.click(screen.getByRole('button', { name: 'Call alpha' }))
    expect(useAppStore.getState().activeCallChamberId).toBe('cham-a')
  })

  test('attaching a file from voice mode switches to keyboard mode ready to send', async () => {
    const client = fakeClient({
      uploadFile: vi.fn(async () => '/api/chambers/cham-a/files/spec.txt'),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ agentRunning: true })],
    })
    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')

    // Starts in voice mode with Attach file available right in the dock.
    expect(screen.queryByRole('textbox')).toBeNull()
    expect(screen.getByRole('button', { name: 'Attach file' })).toBeInTheDocument()

    const fileInput = document.querySelector('input[type="file"]') as HTMLInputElement
    const file = new File(['hello'], 'spec.txt', { type: 'text/plain' })
    await userEvent.upload(fileInput, file)

    // Picking a file switches to text mode with the staged file ready to send.
    expect(screen.getByRole('textbox')).toBeInTheDocument()
    expect(screen.getByText('spec.txt')).toBeInTheDocument()
    await waitFor(() => expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled())
  })

  test('empty voice room shows only a single Call entrance (no duplicate topbar or empty-state orb button)', async () => {
    const client = fakeClient({ getMessages: vi.fn(async () => []) })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)
    expect(await screen.findByText('Ready to talk')).toBeInTheDocument()
    expect(screen.getAllByRole('button', { name: /Call alpha/i })).toHaveLength(1)
  })

  test('saved text draft auto-opens the composer even in voice-first mode', async () => {
    const { draftKey } = await import('../lib/outbox')
    const { accountKey } = await import('../lib/account')
    localStorage.setItem(draftKey(accountKey(ownerCreds), 'cham-a'), 'unfinished draft')
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client: fakeClient(),
      chambers: [makeChamber({ agentRunning: true })],
    })
    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')
    expect(screen.getByRole('textbox')).toHaveValue('unfinished draft')
  })
})

describe('Call summary card and transcript drawer', () => {
  test('renders compact 1-line call pill by default, expands on tap, and fetches transcript', async () => {
    const client = fakeClient()
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ agentRunning: true })],
    })
    render(<ConversationView chamberId="cham-a" />)

    // Collapsed 1-line pill by default: body is hidden until tapped.
    const pill = await screen.findByRole('button', {
      name: /Expand summary for voice call with Friend/i,
    })
    expect(pill).toHaveTextContent('Voice call with Friend')
    expect(pill).toHaveTextContent('2m 15s')
    expect(screen.queryByText(/Discussed the gateway architecture/)).toBeNull()

    // Tapping the pill expands the full summary card inline.
    await userEvent.click(pill)
    expect(screen.getByText(/Discussed the gateway architecture/)).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Transcript' }))
    expect(await screen.findByRole('dialog', { name: 'Call transcript' })).toBeInTheDocument()
    expect(await screen.findByText(/How does routing work/)).toBeInTheDocument()
    expect(client.fetchTextFor).toHaveBeenCalledWith(
      'cham-a',
      '/api/chambers/cham-a/file?path=calls%2F20261213_Friend_call-123.md',
    )
  })

  test('ignores a stale transcript response after the drawer is closed', async () => {
    let resolveTranscript!: (v: string) => void
    const pending = new Promise<string>((resolve) => {
      resolveTranscript = resolve
    })
    const client = fakeClient({ fetchTextFor: vi.fn(() => pending) })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ agentRunning: true })],
    })
    render(<ConversationView chamberId="cham-a" />)
    await userEvent.click(
      await screen.findByRole('button', { name: /Expand summary for voice call with Friend/i }),
    )

    await userEvent.click(screen.getByRole('button', { name: 'Transcript' }))
    expect(await screen.findByRole('dialog', { name: 'Call transcript' })).toBeInTheDocument()

    // Close before the network request finishes.
    await userEvent.click(screen.getByRole('button', { name: 'Close' }))
    expect(screen.queryByRole('dialog', { name: 'Call transcript' })).toBeNull()

    // Late resolution must not reopen the closed sheet.
    resolveTranscript('# Late transcript body')
    await new Promise((r) => setTimeout(r, 20))
    expect(screen.queryByRole('dialog', { name: 'Call transcript' })).toBeNull()
  })
})

describe('ProjectsView quick call button', () => {
  test('shows an icon-only 1-tap Call button per room when voice is enabled', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      connection: 'live',
      chambersLoaded: true,
      chambers: [makeChamber()],
    })
    render(<ProjectsView />)
    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    expect(callBtn).toHaveTextContent('')
    await userEvent.click(callBtn)
    expect(useAppStore.getState().activeCallChamberId).toBe('cham-a')
  })

  test('keeps the quick-call button when voice is unavailable and warns on tap', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: false,
      connection: 'live',
      chambersLoaded: true,
      chambers: [makeChamber()],
    })
    render(<ProjectsView />)
    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    await userEvent.click(callBtn)
    expect(useAppStore.getState().activeCallChamberId).toBeNull()
    expect(screen.getByRole('alert')).toHaveTextContent(/voice agent is not available/i)
    await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }))
    expect(screen.queryByRole('alert')).toBeNull()
  })
})

describe('SettingsTab project folders list', () => {
  function baseStatus(overrides: Partial<ChamberStatus> = {}): ChamberStatus {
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
      project_dirs: ['/home/user/repo-a', '/home/user/repo-b'],
      ...overrides,
    }
  }

  test('displays attached project folders read-only and hides the section when empty', () => {
    const client = fakeClient()
    useAppStore.setState({ client })
    const { rerender } = render(<SettingsTab status={baseStatus()} />)

    const list = screen.getByRole('list', { name: 'Project folders' })
    expect(list).toHaveTextContent('/home/user/repo-a')
    expect(list).toHaveTextContent('/home/user/repo-b')
    expect(screen.queryByRole('textbox', { name: 'Project folders' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Save folders' })).toBeNull()

    rerender(<SettingsTab status={baseStatus({ project_dirs: [] })} />)
    expect(screen.queryByRole('list', { name: 'Project folders' })).toBeNull()
  })
})

describe('voiceSession helpers and lifecycle', () => {
  test('buildVoiceWsUrl maps https/http origins to wss/ws', () => {
    expect(buildVoiceWsUrl('https://hub.example:8443/', '/api/chambers/a/voice?ticket=t')).toBe(
      'wss://hub.example:8443/api/chambers/a/voice?ticket=t',
    )
    expect(buildVoiceWsUrl('http://127.0.0.1:8765', 'api/chambers/a/voice?ticket=t')).toBe(
      'ws://127.0.0.1:8765/api/chambers/a/voice?ticket=t',
    )
  })

  test('microphoneUnavailableReason reports unsupported mic in jsdom', () => {
    expect(microphoneUnavailableReason()).toMatch(/microphone/i)
  })

  test('releases microphone tracks and AudioContext when startup fails after getUserMedia', async () => {
    const stopTrack = vi.fn()
    const closeCtx = vi.fn(async () => {})
    const addModule = vi.fn(async () => {
      throw new Error('worklet failed to load')
    })
    const origMediaDevices = navigator.mediaDevices
    const origAudioCtx = window.AudioContext

    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn(async () => ({
          getTracks: () => [{ stop: stopTrack }],
        })),
      },
    })
    ;(window as unknown as { AudioContext: unknown }).AudioContext = class {
      state = 'running'
      audioWorklet = { addModule }
      close = closeCtx
    }

    const resolveUrl = vi.fn(async () => 'wss://hub.example/api/chambers/a/voice?ticket=t')
    const session = new VoiceSession({
      onPhase: () => {},
      onReady: () => {},
      onCaption: () => {},
      onCard: () => {},
      onLevel: () => {},
      onWarning: () => {},
      onError: () => {},
      onSummaryReady: () => {},
      onClosed: () => {},
    })

    try {
      await expect(session.start(resolveUrl)).rejects.toThrow(/worklet failed/)
      expect(stopTrack).toHaveBeenCalledTimes(1)
      expect(closeCtx).toHaveBeenCalledTimes(1)
      // Ticket minting must not happen before audio worklet setup succeeds.
      expect(resolveUrl).not.toHaveBeenCalled()
    } finally {
      Object.defineProperty(navigator, 'mediaDevices', {
        configurable: true,
        value: origMediaDevices,
      })
      ;(window as unknown as { AudioContext: unknown }).AudioContext = origAudioCtx
    }
  })

  test('hangup timeout delivers onClosed exactly once so CallOverlay cannot stall', async () => {
    vi.useFakeTimers()
    try {
      const onClosed = vi.fn()
      const session = new VoiceSession(
        {
          onPhase: () => {},
          onReady: () => {},
          onCaption: () => {},
          onCard: () => {},
          onLevel: () => {},
          onWarning: () => {},
          onError: () => {},
          onSummaryReady: () => {},
          onClosed,
        },
        50,
      )
      // Attach a stub transport that ignores hangup (simulating a hung summarizer).
      ;(session as unknown as { transport: { sendBinary(): void; sendText(): void; close(): void } }).transport = {
        sendBinary: () => {},
        sendText: () => {},
        close: () => {},
      }
      session.hangup()
      expect(onClosed).not.toHaveBeenCalled()
      vi.advanceTimersByTime(60)
      expect(onClosed).toHaveBeenCalledTimes(1)
      // Calling hangup again must not fire a duplicate terminal callback.
      session.hangup()
      expect(onClosed).toHaveBeenCalledTimes(1)
    } finally {
      vi.useRealTimers()
    }
  })

  test('addHub initializes accessByHub and voiceEnabledByHub immediately in app mode', async () => {
    const backend = new MemoryHubsBackend()
    useAppStore.getState().initApp([], backend, (h) => new HubClient({ token: h.token, baseUrl: h.url }))
    const hub = makeHubAccount({
      url: 'https://hub.example',
      token: 'aa'.repeat(16),
      role: 'invite',
      name: 'Friend',
      trust: { kind: 'https' },
    })
    await useAppStore.getState().addHub(hub, {
      access: 'visitor',
      voiceEnabled: true,
      version: '0.2.8',
    })
    const st = useAppStore.getState()
    expect(st.accessByHub[hub.id]).toBe('visitor')
    expect(st.voiceEnabledByHub[hub.id]).toBe(true)
    expect(st.versionByHub[hub.id]).toBe('0.2.8')
  })

  test('prewarmVoiceAudio unlocks AudioContext synchronously and VoiceSession reuses it', async () => {
    const close = vi.fn(async () => {})
    const instances: Array<{ state: string; resume: ReturnType<typeof vi.fn> }> = []
    const origAudioCtx = window.AudioContext
    const origMediaDevices = navigator.mediaDevices
    const resume = vi.fn(async function (this: { state: string }) {
      this.state = 'running'
    })
    ;(window as unknown as { AudioContext: unknown }).AudioContext = class {
      state = 'suspended'
      resume = resume
      close = close
      audioWorklet = {
        addModule: vi.fn(async () => {
          throw new Error('stop after reuse check')
        }),
      }
      constructor() {
        instances.push(this)
      }
    }
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn(async () => ({ getTracks: () => [{ stop: vi.fn() }] })),
      },
    })
    try {
      const ctx = prewarmVoiceAudio()
      expect(ctx).not.toBeNull()
      expect(instances).toHaveLength(1)
      expect(resume).toHaveBeenCalledTimes(1)

      const session = new VoiceSession({
        onPhase: () => {},
        onReady: () => {},
        onCaption: () => {},
        onCard: () => {},
        onLevel: () => {},
        onWarning: () => {},
        onError: () => {},
        onSummaryReady: () => {},
        onClosed: () => {},
      })
      await expect(session.start('wss://hub.example/voice')).rejects.toThrow(/reuse check/)
      // Reused the prewarmed context rather than constructing a second one.
      expect(instances).toHaveLength(1)
      expect(close).toHaveBeenCalledTimes(1)
    } finally {
      discardPrewarmedVoiceAudio()
      ;(window as unknown as { AudioContext: unknown }).AudioContext = origAudioCtx
      Object.defineProperty(navigator, 'mediaDevices', {
        configurable: true,
        value: origMediaDevices,
      })
    }
  })

  test('CallOverlay displays Owner badge and offers Try again on mic startup failure', async () => {
    const client = fakeClient({
      createVoiceTicket: vi.fn(async () => ({ ws_path: '/api/chambers/cham-a/voice?ticket=t' })),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<CallOverlay chamberId="cham-a" />)
    expect(screen.getByText('Owner')).toBeInTheDocument()
    // jsdom has no navigator.mediaDevices, so CallOverlay shows the error banner with Try again.
    expect(await screen.findByRole('alert')).toHaveTextContent(/microphone/i)
    expect(screen.getByRole('button', { name: 'Try again' })).toBeInTheDocument()
  })
})

describe('Agent-initiated calls UI', () => {
  afterEach(() => {
    resetAppStore()
  })

  test('IncomingCallOverlay displays brief and Answer binds callRequestId synchronously', async () => {
    const declineCallRequest = vi.fn(async () => {})
    const client = fakeClient({ declineCallRequest })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    const call = {
      chamberId: 'cham-a',
      chamberName: 'Alpha',
      requestId: 'req-42',
      subject: 'Pick sync vs async router',
      brief: 'Blocked on choosing the transport architecture.',
      files: ['src/router.rs'],
      urgency: 'urgent' as const,
      createdAt: '2026-06-01T10:00:00',
      expiresAt: '2026-06-01T10:01:30',
    }
    useAppStore.getState().setIncomingCall(call)

    render(<IncomingCallOverlay call={call} />)
    expect(screen.getByText('Urgent call')).toBeInTheDocument()
    expect(screen.getByText('Alpha')).toBeInTheDocument()
    expect(screen.getByText('Pick sync vs async router')).toBeInTheDocument()
    expect(screen.getByText('src/router.rs')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Answer' }))
    const st = useAppStore.getState()
    expect(st.activeCallChamberId).toBe('cham-a')
    expect(st.activeCallRequestId).toBe('req-42')
    expect(st.activeCallCallback).toBe(false)
    expect(st.incomingCall).toBeNull()
    expect(st.view).toEqual({ name: 'conversation', chamberId: 'cham-a' })
  })

  test('IncomingCallOverlay Decline calls API and dismisses incoming call', async () => {
    const declineCallRequest = vi.fn(async () => {})
    const client = fakeClient({ declineCallRequest })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    const call = {
      chamberId: 'cham-a',
      chamberName: 'Alpha',
      requestId: 'req-99',
      subject: 'Quick check-in',
      brief: 'Need 2 minutes.',
      files: [],
      urgency: 'normal' as const,
      createdAt: '2026-06-01T10:00:00',
      expiresAt: '2026-06-01T10:01:30',
    }
    useAppStore.getState().setIncomingCall(call)

    render(<IncomingCallOverlay call={call} />)
    await userEvent.click(screen.getByRole('button', { name: 'Decline' }))
    expect(declineCallRequest).toHaveBeenCalledWith('cham-a', 'req-99')
    expect(useAppStore.getState().incomingCall).toBeNull()
  })

  test('ConversationView renders CallRequestCard with Call back button for owner', async () => {
    const msg: ChamberMessage = {
      id: 'outbox/call-req-1.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: 'Call request: Need design review',
      body: 'Let us walk through the benchmark numbers.',
      timestamp: '2026-06-01T10:00:00',
      session: 1,
      isQuestion: false,
      kind: 'call_request',
      callRequest: {
        request_id: 'req-missed-1',
        subject: 'Need design review',
        urgency: 'urgent',
        status: 'missed',
      },
    }
    const client = fakeClient({
      getMessages: vi.fn(async () => [msg]),
      getMessagePage: vi.fn(async () => ({ messages: [msg], next: null })),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
      messagesByChamber: { 'cham-a': [msg] },
      loadedChambers: ['cham-a'],
    })

    render(<ConversationView chamberId="cham-a" />)
    expect(await screen.findByText('Need design review')).toBeInTheDocument()
    expect(screen.getByText('Missed')).toBeInTheDocument()
    await userEvent.click(screen.getByRole('button', { name: 'Call back' }))

    const st = useAppStore.getState()
    expect(st.activeCallChamberId).toBe('cham-a')
    expect(st.activeCallRequestId).toBe('req-missed-1')
    expect(st.activeCallCallback).toBe(true)
  })

  test('ProjectsView shows Missed call badge instead of ? when hasMissedCall is true', () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client: fakeClient(),
      chambers: [makeChamber({ hasMissedCall: true, hasOpenQuestion: true })],
      chambersLoaded: true,
    })
    render(<ProjectsView />)
    expect(screen.getByText('Missed call')).toBeInTheDocument()
    expect(screen.queryByText('?')).not.toBeInTheDocument()
  })

  test('suspended AudioContext rejects with AudioActivationRequiredError and CallOverlay offers Tap to connect', async () => {
    const origAudioCtx = window.AudioContext
    const origMediaDevices = navigator.mediaDevices
    ;(window as unknown as { AudioContext: unknown }).AudioContext = class {
      state = 'suspended'
      resume = vi.fn(() => new Promise<void>(() => {}))
      close = vi.fn(async () => {})
      audioWorklet = { addModule: vi.fn(async () => {}) }
    }
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn(async () => ({ getTracks: () => [{ stop: vi.fn() }] })),
      },
    })
    try {
      const session = new VoiceSession({
        onPhase: () => {},
        onReady: () => {},
        onCaption: () => {},
        onCard: () => {},
        onLevel: () => {},
        onWarning: () => {},
        onError: () => {},
        onSummaryReady: () => {},
        onClosed: () => {},
      })
      await expect(session.start('wss://hub.example/voice')).rejects.toBeInstanceOf(
        AudioActivationRequiredError,
      )

      const client = fakeClient({
        createVoiceTicket: vi.fn(async () => ({ ws_path: '/api/chambers/cham-a/voice?ticket=t' })),
      })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        client,
        chambers: [makeChamber()],
      })
      render(<CallOverlay chamberId="cham-a" />)
      expect(await screen.findByRole('button', { name: 'Tap to connect' })).toBeInTheDocument()
      // Ticket is never minted before audio activation succeeds.
      expect(client.createVoiceTicket).not.toHaveBeenCalled()
    } finally {
      discardPrewarmedVoiceAudio()
      ;(window as unknown as { AudioContext: unknown }).AudioContext = origAudioCtx
      Object.defineProperty(navigator, 'mediaDevices', {
        configurable: true,
        value: origMediaDevices,
      })
    }
  })

  test('simultaneous incoming calls queue cleanly, terminal IDs cannot resurrect, and CallRequestCard updates live', async () => {
    const msg: ChamberMessage = {
      id: 'outbox/call-req-live.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: 'Call request: Check rollout',
      body: 'Ready to discuss.',
      timestamp: '2026-06-01T10:00:00',
      session: 1,
      isQuestion: false,
      kind: 'call_request',
      callRequest: {
        request_id: 'req-1',
        subject: 'Check rollout',
        urgency: 'normal',
        status: 'ringing',
      },
    }
    const client = fakeClient({
      getMessages: vi.fn(async () => [msg]),
      getMessagePage: vi.fn(async () => ({ messages: [msg], next: null })),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
      messagesByChamber: { 'cham-a': [msg] },
      loadedChambers: ['cham-a'],
    })

    const call1 = {
      chamberId: 'cham-a',
      chamberName: 'Alpha',
      requestId: 'req-1',
      subject: 'First call',
      brief: 'Brief 1',
      files: [],
      urgency: 'normal' as const,
      createdAt: '2026-06-01T10:00:00',
      expiresAt: '2026-06-01T10:02:00',
    }
    const call2 = {
      chamberId: 'cham-b',
      chamberName: 'Beta',
      requestId: 'req-2',
      subject: 'Second call',
      brief: 'Brief 2',
      files: [],
      urgency: 'urgent' as const,
      createdAt: '2026-06-01T10:00:05',
      expiresAt: '2026-06-01T10:02:05',
    }

    const st = useAppStore.getState()
    st.setIncomingCall(call1)
    st.setIncomingCall(call2)
    // Both calls are queued (urgent jumps ahead without overwriting normal call1).
    expect(useAppStore.getState().incomingCall?.requestId).toBe('req-2')
    expect(useAppStore.getState().incomingCalls.map((c) => c.requestId)).toEqual(['req-2', 'req-1'])

    render(<ConversationView chamberId="cham-a" />)
    expect(await screen.findByRole('button', { name: 'Answer' })).toBeEnabled()

    // Claiming req-1 leaves req-2 queued and updates CallRequestCard live to disabled "In call".
    useAppStore.getState().clearIncomingCall('req-1', { chamberId: 'cham-a', reason: 'claimed' })
    expect(useAppStore.getState().incomingCall?.requestId).toBe('req-2')
    expect(
      useAppStore.getState().messagesByChamber['cham-a'][0].callRequest?.status,
    ).toBe('claimed')

    // Replaying a late SSE CallRing for terminal req-1 must NOT resurrect it.
    useAppStore.getState().setIncomingCall(call1)
    expect(useAppStore.getState().incomingCalls.map((c) => c.requestId)).toEqual(['req-2'])

    const inCallBtn = await screen.findByRole('button', { name: 'In call' })
    expect(inCallBtn).toBeDisabled()
  })

  test('provisional answered reservation allows live restored call_ring, while terminal decline does not', () => {
    const hubId = 'aabbccdd'
    const call = {
      chamberId: `${hubId}:cham-a`,
      chamberName: 'Fugu',
      requestId: 'req-restore',
      subject: 'Retry ring',
      brief: 'Brief',
      files: [],
      urgency: 'normal' as const,
      createdAt: '2026-06-01T10:00:00',
      expiresAt: '2026-06-01T10:02:00',
    }
    const st = useAppStore.getState()
    st.setIncomingCall(call, { live: true })
    expect(useAppStore.getState().incomingCall?.requestId).toBe('req-restore')

    // Provisional ticket reservation clears the overlay temporarily.
    st.clearIncomingCall('req-restore', { hubId, chamberId: `${hubId}:cham-a`, reason: 'answered' })
    expect(useAppStore.getState().incomingCall).toBeNull()

    // Non-live replay stays suppressed, but an authoritative live restored ring brings it back.
    st.setIncomingCall(call)
    expect(useAppStore.getState().incomingCall).toBeNull()
    st.setIncomingCall(call, { live: true })
    expect(useAppStore.getState().incomingCall?.requestId).toBe('req-restore')

    // Terminal decline stays permanently suppressed even for live events.
    st.clearIncomingCall('req-restore', { hubId, chamberId: `${hubId}:cham-a`, reason: 'declined' })
    st.setIncomingCall(call, { live: true })
    expect(useAppStore.getState().incomingCall).toBeNull()
  })

  test('macOS IncomingCallOverlay falls back to Web Audio unless native ringtone is confirmed active', () => {
    const origUa = navigator.userAgent
    const origAudioCtx = window.AudioContext
    let audioCreations = 0
    class FakeAudioContext {
      state = 'running'
      currentTime = 0
      destination = {}
      constructor() {
        audioCreations += 1
      }
      createOscillator() {
        return {
          type: 'sine',
          frequency: { value: 0 },
          connect() {},
          start() {},
          stop() {},
        }
      }
      createGain() {
        return {
          gain: { setValueAtTime() {}, exponentialRampToValueAtTime() {} },
          connect() {},
        }
      }
      close() {
        return Promise.resolve()
      }
    }
    try {
      ;(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
      Object.defineProperty(navigator, 'userAgent', {
        value: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15',
        configurable: true,
      })
      ;(window as unknown as { AudioContext: unknown }).AudioContext = FakeAudioContext

      const hubId = '11223344'
      const call = {
        chamberId: `${hubId}:cham-a`,
        chamberName: 'Ninth Hub',
        requestId: 'req-excluded',
        subject: 'Excluded hub call',
        brief: 'Brief',
        files: [],
        urgency: 'normal' as const,
        createdAt: '2026-06-01T10:00:00',
        expiresAt: '2026-06-01T10:02:00',
      }
      // Without confirmed native audio, Web Audio fallback MUST fire.
      const { unmount } = render(<IncomingCallOverlay call={call} />)
      expect(audioCreations).toBe(1)
      unmount()

      // With confirmed native audio for this specific call, Web Audio is suppressed.
      audioCreations = 0
      useAppStore.getState().setNativeRingPlaying('req-excluded', true, hubId)
      const { unmount: unmount2 } = render(<IncomingCallOverlay call={call} />)
      expect(audioCreations).toBe(0)
      unmount2()
    } finally {
      delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
      Object.defineProperty(navigator, 'userAgent', { value: origUa, configurable: true })
      ;(window as unknown as { AudioContext: unknown }).AudioContext = origAudioCtx
    }
  })

  test('startCall increments activeCallSessionId so CallOverlay remounts cleanly per session', () => {
    const s = useAppStore.getState()
    const before = s.activeCallSessionId
    s.startCall('cham-a', { callRequestId: 'req-1' })
    const first = useAppStore.getState().activeCallSessionId
    expect(first).toBeGreaterThan(before)
    useAppStore.getState().endCall()
    useAppStore.getState().startCall('cham-a', { callRequestId: 'req-2' })
    expect(useAppStore.getState().activeCallSessionId).toBeGreaterThan(first)
  })

  test('enableWebPush rolls back and stays disabled when hub subscribePush fails, and logout unsubscribes', async () => {
    const origSw = navigator.serviceWorker
    const origPushManager = (window as unknown as { PushManager?: unknown }).PushManager
    const origNotif = window.Notification

    // Valid 65-byte uncompressed P-256 base64url key (0x04 + 64 zero bytes).
    const keyBytes = new Uint8Array(65)
    keyBytes[0] = 4
    const vapidB64 = btoa(String.fromCharCode(...keyBytes))
      .replace(/\+/g, '-')
      .replace(/\//g, '_')
      .replace(/=+$/, '')

    let activeSub: {
      endpoint: string
      options: { applicationServerKey: ArrayBuffer }
      toJSON: () => { endpoint: string; keys: { p256dh: string; auth: string } }
      unsubscribe: ReturnType<typeof vi.fn>
    } | null = null

    const unsubscribe = vi.fn(async () => {
      activeSub = null
      return true
    })
    const subscribe = vi.fn(async () => {
      activeSub = {
        endpoint: 'https://push.example/sub/1',
        options: { applicationServerKey: keyBytes.buffer },
        toJSON: () => ({
          endpoint: 'https://push.example/sub/1',
          keys: { p256dh: 'p256dh-key', auth: 'auth-key' },
        }),
        unsubscribe,
      }
      return activeSub
    })
    const controllerPost = vi.fn()
    Object.defineProperty(navigator, 'serviceWorker', {
      configurable: true,
      value: {
        ready: Promise.resolve({
          pushManager: {
            getSubscription: vi.fn(async () => activeSub),
            subscribe,
          },
        }),
        controller: { postMessage: controllerPost },
      },
    })
    ;(window as unknown as { PushManager?: unknown }).PushManager = function PushManager() {}
    ;(window as unknown as { Notification: unknown }).Notification = {
      permission: 'granted',
      requestPermission: vi.fn(async () => 'granted'),
    }

    try {
      // 1) Hub subscribe failure rolls back the fresh browser subscription and leaves it disabled.
      const failingClient = fakeClient({
        getVapidKey: vi.fn(async () => ({ public_key: vapidB64 })),
        subscribePush: vi.fn(async () => {
          throw new Error('hub rejected push')
        }),
      })
      await expect(enableWebPush(failingClient)).rejects.toThrow('hub rejected push')
      expect(unsubscribe).toHaveBeenCalledTimes(1)
      expect(await getActiveWebPushSubscription()).toBeNull()

      // 2) Hub subscribe success persists ack, and logout() unsubscribes + closes SW notifications.
      const okClient = new HubClient({ token: ownerCreds.token })
      vi.spyOn(okClient, 'getVapidKey').mockResolvedValue({
        public_key: vapidB64,
        subscription_count: 0,
      })
      vi.spyOn(okClient, 'subscribePush').mockResolvedValue({ subscription_count: 1 })
      const unsubscribePush = vi
        .spyOn(okClient, 'unsubscribePush')
        .mockResolvedValue({ subscription_count: 0 })
      await enableWebPush(okClient)
      expect(await getActiveWebPushSubscription()).not.toBeNull()

      useAppStore.setState({ creds: ownerCreds, client: okClient, activeCallChamberId: 'cham-a' })
      useAppStore.getState().logout()
      await waitFor(() => expect(unsubscribePush).toHaveBeenCalledWith('https://push.example/sub/1'))
      expect(controllerPost).toHaveBeenCalledWith({
        type: 'CRYO_CLOSE_CALL_NOTIFICATIONS',
        requestId: '',
      })
      expect(useAppStore.getState().activeCallChamberId).toBeNull()
      expect(await getActiveWebPushSubscription()).toBeNull()
    } finally {
      Object.defineProperty(navigator, 'serviceWorker', { configurable: true, value: origSw })
      ;(window as unknown as { PushManager?: unknown }).PushManager = origPushManager
      ;(window as unknown as { Notification: unknown }).Notification = origNotif
    }
  })

  test('setMessages drops non-overlapping older history on reconnect and reports preservedOlder=false', () => {
    const mk = (id: string, sec: number): ChamberMessage => ({
      id,
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: id,
      body: id,
      timestamp: `2026-06-01T10:00:${String(sec).padStart(2, '0')}`,
      session: 1,
      isQuestion: false,
      kind: 'message',
    })
    const store = useAppStore.getState()
    store.setMessages('cham-a', [mk('m1', 1), mk('m2', 2), mk('m3', 3)])

    // Overlapping latest page preserves older m1 cleanly.
    expect(
      store.setMessages('cham-a', [mk('m2', 2), mk('m3', 3), mk('m4', 4)], { preserveOlder: true }),
    ).toBe(true)
    expect(useAppStore.getState().messagesByChamber['cham-a'].map((m) => m.id)).toEqual([
      'm1',
      'm2',
      'm3',
      'm4',
    ])

    // Disjoint snapshot after a long offline gap drops older messages so no silent hole forms.
    expect(
      store.setMessages('cham-a', [mk('m10', 10), mk('m11', 11)], { preserveOlder: true }),
    ).toBe(false)
    expect(useAppStore.getState().messagesByChamber['cham-a'].map((m) => m.id)).toEqual([
      'm10',
      'm11',
    ])
  })

  test('CallOverlay minimizes into a live bar without restarting the call and expands cleanly', async () => {
    const origAudioCtx = window.AudioContext
    const origMediaDevices = navigator.mediaDevices
    const startSpy = vi
      .spyOn(VoiceSession.prototype, 'start')
      .mockImplementation(async () => new Promise<void>(() => {}))
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    try {
      const client = fakeClient({
        createVoiceTicket: vi.fn(async () => ({ ws_path: '/api/chambers/cham-a/voice?ticket=t' })),
      })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        client,
        chambers: [makeChamber()],
      })
      useAppStore.getState().startCall('cham-a')
      const sessionId = useAppStore.getState().activeCallSessionId

      render(<CallOverlay chamberId="cham-a" />)
      expect(screen.getByRole('dialog', { name: 'Voice call' })).toBeInTheDocument()

      await userEvent.click(screen.getByRole('button', { name: 'Minimize call' }))
      expect(useAppStore.getState().callMinimized).toBe(true)
      const bar = screen.getByRole('region', { name: 'Active voice call' })
      expect(bar).toHaveTextContent('alpha')
      expect(disposeSpy).not.toHaveBeenCalled()

      // Tapping Mute on the mini bar toggles mute without expanding.
      await userEvent.click(screen.getByRole('button', { name: 'Mute microphone' }))
      expect(screen.getByRole('button', { name: 'Unmute microphone' })).toBeInTheDocument()
      expect(useAppStore.getState().callMinimized).toBe(true)

      // Calling startCall on the same chamber while minimized expands instead of restarting.
      act(() => {
        useAppStore.getState().startCall('cham-a')
      })
      expect(useAppStore.getState().callMinimized).toBe(false)
      expect(useAppStore.getState().activeCallSessionId).toBe(sessionId)
      expect(startSpy).toHaveBeenCalledTimes(1)

      // Minimize again and expand via the mini bar tap.
      await userEvent.click(await screen.findByRole('button', { name: 'Minimize call' }))
      await userEvent.click(screen.getByRole('button', { name: 'Return to call with alpha' }))
      expect(useAppStore.getState().callMinimized).toBe(false)
    } finally {
      startSpy.mockRestore()
      disposeSpy.mockRestore()
      ;(window as unknown as { AudioContext: unknown }).AudioContext = origAudioCtx
      Object.defineProperty(navigator, 'mediaDevices', {
        configurable: true,
        value: origMediaDevices,
      })
    }
  })

  test('ProjectsView shows a missed-call hotline strip at top and formats call summary previews', async () => {
    const missedReqMsg: ChamberMessage = {
      id: 'outbox/call-req-hotline.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: 'Call request: Review decoder bench',
      body: 'Benchmarks finished.',
      timestamp: '2026-06-01T10:00:00',
      session: 1,
      isQuestion: false,
      kind: 'call_request',
      callRequest: {
        request_id: 'req-hot-1',
        subject: 'Review decoder bench',
        urgency: 'urgent',
        status: 'missed',
      },
    }
    const summaryChamber = makeChamber({ id: 'cham-b', name: 'beta' })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client: fakeClient(),
      chambers: [makeChamber({ hasMissedCall: true }), summaryChamber],
      messagesByChamber: {
        'cham-a': [missedReqMsg],
        'cham-b': [makeCallSummary({ chamberId: 'cham-b' })],
      },
      chambersLoaded: true,
    })

    render(<ProjectsView />)
    const strip = screen.getByRole('region', { name: 'Missed calls' })
    expect(strip).toHaveTextContent('alpha tried to call')
    expect(strip).toHaveTextContent('Review decoder bench')
    expect(screen.getByText(/Call \(2m 15s\)/)).toBeInTheDocument()

    await userEvent.click(within(strip).getByRole('button', { name: 'Call back alpha' }))
    const st = useAppStore.getState()
    expect(st.activeCallChamberId).toBe('cham-a')
    expect(st.activeCallRequestId).toBe('req-hot-1')
    expect(st.activeCallCallback).toBe(true)
  })

  test('ConversationView voice dock switches primary CTA to Call back when a call was missed', async () => {
    const missedReqMsg: ChamberMessage = {
      id: 'outbox/call-req-dock.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: 'Call request: Check benchmark',
      body: 'Ready to walk through results.',
      timestamp: '2026-06-01T10:00:00',
      session: 1,
      isQuestion: false,
      kind: 'call_request',
      callRequest: {
        request_id: 'req-dock-1',
        subject: 'Check benchmark',
        urgency: 'urgent',
        status: 'missed',
      },
    }
    const client = fakeClient({
      getMessages: vi.fn(async () => [missedReqMsg]),
      getMessagePage: vi.fn(async () => ({ messages: [missedReqMsg], next: null })),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ hasMissedCall: true })],
      messagesByChamber: { 'cham-a': [missedReqMsg] },
      loadedChambers: ['cham-a'],
    })

    render(<ConversationView chamberId="cham-a" />)
    const hero = await screen.findByRole('button', { name: 'Call back alpha' })
    await userEvent.click(hero)
    const st = useAppStore.getState()
    expect(st.activeCallChamberId).toBe('cham-a')
    expect(st.activeCallRequestId).toBe('req-dock-1')
    expect(st.activeCallCallback).toBe(true)
  })

  test('starting another call while already in a call is refused without dropping or unmuting', () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      chambers: [makeChamber({ id: 'cham-a', name: 'alpha' }), makeChamber({ id: 'cham-b', name: 'beta' })],
    })
    expect(useAppStore.getState().startCall('cham-a')).toBe(true)
    const firstSession = useAppStore.getState().activeCallSessionId
    useAppStore.getState().setCallMinimized(true)

    // Trying to call cham-b or a historical callback card while cham-a is live must be refused.
    expect(useAppStore.getState().startCall('cham-b')).toBe(false)
    expect(useAppStore.getState().activeCallChamberId).toBe('cham-a')
    expect(useAppStore.getState().activeCallSessionId).toBe(firstSession)
    expect(useAppStore.getState().callNotice).toMatch(/End your current voice call/i)

    expect(
      useAppStore.getState().startCall('cham-a', { callRequestId: 'old-req', callback: true }),
    ).toBe(false)
    expect(useAppStore.getState().activeCallSessionId).toBe(firstSession)
  })

  test('ProjectsView uses authoritative latestMissedCall on cold cache and never places an ordinary call without a requestId', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      connection: 'live',
      chambersLoaded: true,
      chambers: [
        makeChamber({
          id: 'cham-a',
          name: 'alpha',
          hasMissedCall: true,
          latestMissedCall: {
            requestId: 'req-index-9',
            subject: 'Index-provided brief',
            urgency: 'urgent',
            createdAt: '2026-06-01T10:00:00',
          },
        }),
        makeChamber({
          id: 'cham-b',
          name: 'beta',
          hasMissedCall: true,
          latestMissedCall: null,
        }),
      ],
      messagesByChamber: {},
    })

    render(<ProjectsView />)
    const strip = screen.getByRole('region', { name: 'Missed calls' })
    expect(strip).toHaveTextContent('Index-provided brief')

    // Authoritative latestMissedCall binds requestId even with zero cached messages.
    await userEvent.click(within(strip).getByRole('button', { name: 'Call back alpha' }))
    expect(useAppStore.getState().activeCallChamberId).toBe('cham-a')
    expect(useAppStore.getState().activeCallRequestId).toBe('req-index-9')
    expect(useAppStore.getState().activeCallCallback).toBe(true)

    // End first call; tapping beta (hasMissedCall without requestId on older hub) navigates instead of calling.
    act(() => {
      useAppStore.getState().endCall()
    })
    await userEvent.click(within(strip).getByRole('button', { name: 'Open beta missed call' }))
    expect(useAppStore.getState().activeCallChamberId).toBeNull()
    expect(useAppStore.getState().view).toEqual({ name: 'conversation', chamberId: 'cham-b' })
  })

  test('collapsing the composer preserves in-flight uploads, transfers focus, and late whoami keeps active composer open', async () => {
    let resolveUpload!: (url: string) => void
    const uploadPromise = new Promise<string>((resolve) => {
      resolveUpload = resolve
    })
    const client = fakeClient({
      uploadFile: vi.fn(() => uploadPromise),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: false,
      client,
      chambers: [makeChamber({ agentRunning: true })],
    })

    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')

    // User switches to keyboard and begins typing before whoami flips voiceEnabled to true.
    await userEvent.click(screen.getByRole('button', { name: 'Switch to keyboard' }))
    const box = screen.getByRole('textbox')
    await userEvent.type(box, 'keep typing')
    act(() => {
      useAppStore.getState().setVoiceEnabled(true)
    })
    // Composer must stay open instead of vanishing mid-edit.
    expect(screen.getByRole('textbox')).toHaveValue('keep typing')

    // Stage an attachment that is still uploading, then collapse the composer.
    const fileInput = document.querySelector('input[type="file"]') as HTMLInputElement
    const file = new File(['hello'], 'notes.txt', { type: 'text/plain' })
    await userEvent.upload(fileInput, file)
    expect(screen.getByText('notes.txt')).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Switch to voice' }))
    const keyboardBtn = screen.getByRole('button', { name: 'Switch to keyboard' })
    expect(document.activeElement).toBe(keyboardBtn)
    // Staged file stays visible even in voice mode!
    expect(screen.getByText('notes.txt')).toBeInTheDocument()

    // Finish the upload while in voice mode, then switch back to keyboard: file must still be ready!
    await act(async () => {
      resolveUpload('/api/chambers/cham-a/files/notes.txt')
      await Promise.resolve()
    })
    await userEvent.click(keyboardBtn)
    expect(screen.getByText('notes.txt')).toBeInTheDocument()
    expect(screen.getByRole('button', { name: 'Send' })).toBeEnabled()
  })

  test('failed callback pre-ticket preserves missed status; stale ringing history cannot resurrect resolved calls', () => {
    const olderDeclined: ChamberMessage = {
      id: 'outbox/call-req-old.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: 'Older',
      body: 'Older',
      timestamp: '2026-06-01T09:00:00',
      session: 1,
      isQuestion: false,
      kind: 'call_request',
      callRequest: { request_id: 'req-old', subject: 'Older', urgency: 'normal', status: 'declined' },
    }
    const newerMissed: ChamberMessage = {
      id: 'outbox/call-req-new.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: 'Newer',
      body: 'Newer',
      timestamp: '2026-06-01T10:00:00',
      session: 1,
      isQuestion: false,
      kind: 'call_request',
      callRequest: { request_id: 'req-new', subject: 'Newer', urgency: 'urgent', status: 'missed' },
    }
    useAppStore.setState({
      creds: ownerCreds,
      hubRole: 'owner',
      voiceEnabled: true,
      chambers: [makeChamber({ hasMissedCall: true })],
      messagesByChamber: { 'cham-a': [olderDeclined, newerMissed] },
    })

    // Starting a callback and ending before createVoiceTicket must leave req-new as 'missed'.
    useAppStore.getState().startCall('cham-a', { callRequestId: 'req-new', callback: true })
    useAppStore.getState().endCall()
    expect(useAppStore.getState().messagesByChamber['cham-a'][1].callRequest?.status).toBe('missed')

    // Terminal SSE decline cannot be reverted back to 'ringing' by a stale history fetch.
    useAppStore.getState().clearIncomingCall('req-ring-1', { chamberId: 'cham-a', reason: 'declined' })
    const staleRing: ChamberMessage = {
      ...newerMissed,
      id: 'outbox/call-req-ring.md',
      callRequest: { request_id: 'req-ring-1', subject: 'Stale', urgency: 'normal', status: 'ringing' },
    }
    useAppStore.getState().setMessages('cham-a', [staleRing])
    expect(useAppStore.getState().messagesByChamber['cham-a'][0].callRequest?.status).toBe('declined')
  })

  test('minimized call stays accessible inside Sheet, delegated cards & warnings surface, and Escape respects LIFO stack', async () => {
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    const startSpy = vi.spyOn(VoiceSession.prototype, 'start').mockImplementation(async function (
      this: VoiceSession,
    ) {
      capturedCallbacks = (this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] }).cb
      return new Promise<void>(() => {})
    })
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    try {
      const client = fakeClient({
        createVoiceTicket: vi.fn(async () => ({ ws_path: '/api/chambers/cham-a/voice?ticket=t' })),
      })
      useAppStore.setState({
        creds: ownerCreds,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        client,
        chambers: [makeChamber()],
      })
      useAppStore.getState().startCall('cham-a')
      const onSheetClose = vi.fn()

      const { rerender } = render(
        <>
          <CallOverlay chamberId="cham-a" />
          <Sheet title="Transcript" label="Call transcript" onClose={onSheetClose}>
            <p>Transcript body</p>
          </Sheet>
        </>,
      )

      // Minimize the call while Sheet is open: MiniCallBar renders inside the Sheet!
      act(() => {
        useAppStore.getState().setCallMinimized(true)
      })
      const sheetDialog = screen.getByRole('dialog', { name: 'Call transcript' })
      expect(sheetDialog).toHaveTextContent('alpha')

      // Wire-format `delegated` card activates the handoff chip/indicator, and `warning` surfaces in mini-bar.
      act(() => {
        capturedCallbacks?.onCard({
          id: 'c1',
          kind: 'delegated',
          title: 'Queued for agent: Run tests',
          body: 'Run cargo test',
        })
      })
      expect(sheetDialog).toHaveTextContent(/Delegated/)

      act(() => {
        capturedCallbacks?.onWarning('1 minute remaining on this voice call.')
      })
      expect(sheetDialog).toHaveTextContent('1 minute remaining on this voice call.')

      // Auto-expand CallOverlay on error (so CallOverlay is now TOPMOST in LIFO stack over Sheet).
      act(() => {
        capturedCallbacks?.onError('Provider disconnected')
      })
      rerender(
        <>
          <CallOverlay chamberId="cham-a" />
          <Sheet title="Transcript" label="Call transcript" onClose={onSheetClose}>
            <p>Transcript body</p>
          </Sheet>
        </>,
      )
      expect(useAppStore.getState().callMinimized).toBe(false)

      // Pressing Escape must close CallOverlay (topmost), NOT the underlying Sheet!
      await userEvent.keyboard('{Escape}')
      expect(onSheetClose).not.toHaveBeenCalled()
      expect(useAppStore.getState().activeCallChamberId).toBeNull()
    } finally {
      startSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('offline hub keeps Call visible and warns when tapped instead of advertising Voice ready 24/7', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      connection: 'offline',
      client: fakeClient(),
      chambers: [makeChamber({ agentRunning: false })],
    })
    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')
    expect(screen.getByText('Offline — voice unavailable')).toBeInTheDocument()
    const callBtn = screen.getByRole('button', { name: 'Call alpha' })
    expect(callBtn).toBeEnabled()
    await userEvent.click(callBtn)
    expect(useAppStore.getState().activeCallChamberId).toBeNull()
    expect(screen.getByRole('alert')).toHaveTextContent(/offline/i)
  })

  test('VoiceSession retries once on transient pre-open code 1006 and surfaces CSP violations without retrying', async () => {
    const origAudioCtx = window.AudioContext
    const origWorklet = window.AudioWorkletNode
    const origMediaDevices = navigator.mediaDevices
    const origWebSocket = window.WebSocket

    class FakeAudioCtx {
      state = 'running'
      destination = {}
      audioWorklet = { addModule: vi.fn(async () => {}) }
      resume = vi.fn(async () => {})
      close = vi.fn(async () => {})
      createMediaStreamSource = vi.fn(() => ({ connect: vi.fn(), disconnect: vi.fn() }))
      createGain = vi.fn(() => ({ gain: { value: 0 }, connect: vi.fn(), disconnect: vi.fn() }))
    }
    class FakeWorkletNode {
      port = { onmessage: null as unknown, postMessage: vi.fn() }
      connect = vi.fn()
      disconnect = vi.fn()
    }
    ;(window as unknown as { AudioContext: unknown }).AudioContext = FakeAudioCtx
    ;(window as unknown as { AudioWorkletNode: unknown }).AudioWorkletNode = FakeWorkletNode
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn(async () => ({ getTracks: () => [{ stop: vi.fn() }] })),
      },
    })

    try {
      // Case 1: First attempt drops pre-open with code 1006; automatic retry opens cleanly.
      const urls: string[] = []
      let mode: 'retry-then-open' | 'csp-block' = 'retry-then-open'
      class FakeWebSocket {
        static OPEN = 1
        static CONNECTING = 0
        readyState = 0
        binaryType = 'blob'
        onopen: (() => void) | null = null
        onmessage: ((e: { data: unknown }) => void) | null = null
        onerror: (() => void) | null = null
        onclose: ((e: { code: number; reason: string }) => void) | null = null
        send = vi.fn()
        close = vi.fn(() => {
          this.readyState = 3
        })
        constructor(url: string) {
          urls.push(url)
          queueMicrotask(() => {
            if (mode === 'retry-then-open') {
              if (urls.length === 1) {
                this.onerror?.()
                this.onclose?.({ code: 1006, reason: '' })
              } else {
                this.readyState = 1
                this.onopen?.()
              }
            } else {
              const ev = new Event('securitypolicyviolation') as Event & {
                effectiveDirective: string
                blockedURI: string
              }
              ev.effectiveDirective = 'connect-src'
              ev.blockedURI = url
              window.dispatchEvent(ev)
              this.onerror?.()
              this.onclose?.({ code: 1006, reason: '' })
            }
          })
        }
      }
      ;(window as unknown as { WebSocket: unknown }).WebSocket = FakeWebSocket

      const onClosed = vi.fn()
      const session1 = new VoiceSession({
        onPhase: () => {},
        onReady: () => {},
        onCaption: () => {},
        onCard: () => {},
        onLevel: () => {},
        onWarning: () => {},
        onError: () => {},
        onSummaryReady: () => {},
        onClosed,
      })
      await session1.start('wss://hub.example/api/chambers/fugu/voice?ticket=abc')
      expect(urls).toEqual([
        'wss://hub.example/api/chambers/fugu/voice?ticket=abc',
        'wss://hub.example/api/chambers/fugu/voice?ticket=abc',
      ])
      expect(session1.isConnected()).toBe(true)
      expect(onClosed).not.toHaveBeenCalled()
      session1.dispose()

      // Case 2: CSP securitypolicyviolation reports reload guidance and does NOT retry.
      urls.length = 0
      mode = 'csp-block'
      const session2 = new VoiceSession({
        onPhase: () => {},
        onReady: () => {},
        onCaption: () => {},
        onCard: () => {},
        onLevel: () => {},
        onWarning: () => {},
        onError: () => {},
        onSummaryReady: () => {},
        onClosed: () => {},
      })
      await expect(
        session2.start('wss://hub.example/api/chambers/fugu/voice?ticket=def'),
      ).rejects.toThrow(/blocked by page CSP \(connect-src\)/)
      expect(urls).toHaveLength(1)

      // Case 3: Delayed error/close on failed Socket 1 cannot kill healthy Socket 2,
      // and dispose() during an in-flight connect aborts the pending socket immediately.
      const sockets: FakeWebSocket[] = []
      class TrackingWebSocket extends FakeWebSocket {
        constructor(url: string) {
          super(url)
          sockets.push(this)
        }
      }
      ;(window as unknown as { WebSocket: unknown }).WebSocket = TrackingWebSocket
      urls.length = 0
      mode = 'retry-then-open'
      const onError3 = vi.fn()
      const onClosed3 = vi.fn()
      const session3 = new VoiceSession({
        onPhase: () => {},
        onReady: () => {},
        onCaption: () => {},
        onCard: () => {},
        onLevel: () => {},
        onWarning: () => {},
        onError: onError3,
        onSummaryReady: () => {},
        onClosed: onClosed3,
      })
      await session3.start('wss://hub.example/api/chambers/fugu/voice?ticket=ghi')
      expect(sockets).toHaveLength(2)
      // Simulate delayed events firing on already-failed socket 1 after socket 2 opened.
      sockets[0].onerror?.()
      sockets[0].onclose?.({ code: 1006, reason: '' })
      expect(onError3).not.toHaveBeenCalled()
      expect(onClosed3).not.toHaveBeenCalled()
      expect(session3.isConnected()).toBe(true)
      session3.dispose()

      // Case 4: dispose() mid-connect closes the pending WebSocket immediately.
      const pendingSockets: Array<{ close: ReturnType<typeof vi.fn>; readyState: number }> = []
      class HangingWebSocket {
        static OPEN = 1
        static CONNECTING = 0
        readyState = 0
        binaryType = 'blob'
        onopen: (() => void) | null = null
        onmessage: ((e: { data: unknown }) => void) | null = null
        onerror: (() => void) | null = null
        onclose: ((e: { code: number; reason: string }) => void) | null = null
        send = vi.fn()
        close = vi.fn(() => {
          this.readyState = 3
        })
        constructor() {
          pendingSockets.push(this)
        }
      }
      ;(window as unknown as { WebSocket: unknown }).WebSocket = HangingWebSocket
      const session4 = new VoiceSession({
        onPhase: () => {},
        onReady: () => {},
        onCaption: () => {},
        onCard: () => {},
        onLevel: () => {},
        onWarning: () => {},
        onError: () => {},
        onSummaryReady: () => {},
        onClosed: () => {},
      })
      const startPromise = session4.start('wss://hub.example/api/chambers/fugu/voice?ticket=jkl')
      await vi.waitFor(() => expect(pendingSockets).toHaveLength(1))
      session4.dispose()
      await expect(startPromise).rejects.toThrow(/canceled before connecting/)
      expect(pendingSockets[0].close).toHaveBeenCalledTimes(1)
    } finally {
      ;(window as unknown as { AudioContext: unknown }).AudioContext = origAudioCtx
      ;(window as unknown as { AudioWorkletNode: unknown }).AudioWorkletNode = origWorklet
      ;(window as unknown as { WebSocket: unknown }).WebSocket = origWebSocket
      Object.defineProperty(navigator, 'mediaDevices', {
        configurable: true,
        value: origMediaDevices,
      })
    }
  })

  test('owner can dismiss missed call notifications from both ProjectsView strip and ConversationView card', async () => {
    const dismissCallRequest = vi.fn(async () => {})
    const missedMsg: ChamberMessage = {
      id: 'outbox/call-req-miss.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      timestamp: '2026-12-14T13:30:19',
      sender: 'agent',
      subject: 'Call request: 1-min reminder',
      body: 'Time is up.',
      session: 3,
      isQuestion: false,
      kind: 'call_request',
      callRequest: {
        request_id: 'req-dismiss-1',
        subject: '1-min reminder',
        urgency: 'normal',
        status: 'missed',
      },
    }
    const client = fakeClient({ dismissCallRequest })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      connection: 'live',
      client,
      chambers: [
        makeChamber({
          hasMissedCall: true,
          latestMissedCall: {
            requestId: 'req-dismiss-1',
            subject: '1-min reminder',
            urgency: 'normal',
            createdAt: '2026-12-14T13:30:19',
          },
        }),
      ],
      messagesByChamber: { 'cham-a': [missedMsg] },
      loadedChambers: ['cham-a'],
    })

    const { unmount } = render(<ProjectsView />)
    const strip = screen.getByRole('region', { name: 'Missed calls' })
    await userEvent.click(within(strip).getByRole('button', { name: 'Dismiss missed call from alpha' }))
    expect(dismissCallRequest).toHaveBeenCalledWith('cham-a', 'req-dismiss-1')
    expect(useAppStore.getState().chambers[0].hasMissedCall).toBe(false)
    expect(screen.queryByRole('region', { name: 'Missed calls' })).not.toBeInTheDocument()
    unmount()

    // Re-arm and verify Dismiss inside ConversationView CallRequestCard too.
    dismissCallRequest.mockClear()
    useAppStore.setState({
      chambers: [
        makeChamber({
          hasMissedCall: true,
          latestMissedCall: {
            requestId: 'req-dismiss-1',
            subject: '1-min reminder',
            urgency: 'normal',
            createdAt: '2026-12-14T13:30:19',
          },
        }),
      ],
    })
    render(<ConversationView chamberId="cham-a" />)
    await userEvent.click(screen.getByRole('button', { name: 'Dismiss' }))
    expect(dismissCallRequest).toHaveBeenCalledWith('cham-a', 'req-dismiss-1')
    expect(useAppStore.getState().chambers[0].hasMissedCall).toBe(false)
  })

  test('discuss-only visitor call shows privacy notice only when hub confirms recorded=false and uses clean hangup label', async () => {
    let capturedSession: VoiceSession | null = null
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    const startSpy = vi.spyOn(VoiceSession.prototype, 'start').mockImplementation(async function (
      this: VoiceSession,
    ) {
      capturedSession = this
      capturedCallbacks = (this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] }).cb
      return new Promise<void>(() => {})
    })
    const isConnectedSpy = vi.spyOn(VoiceSession.prototype, 'isConnected').mockReturnValue(true)
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    try {
      const client = fakeClient({
        createVoiceTicket: vi.fn(async () => ({ ws_path: '/api/chambers/cham-a/voice?ticket=t' })),
      })
      useAppStore.setState({
        creds: { token: 'v', name: 'visitor', role: 'invite' },
        hubRole: 'invite',
        hubAccess: 'visitor',
        voiceEnabled: true,
        client,
        chambers: [makeChamber()],
      })
      useAppStore.getState().startCall('cham-a')
      const { unmount } = render(<CallOverlay chamberId="cham-a" />)

      // Older hubs omit `recorded` (treated as recorded=true) -> must NOT promise privacy.
      act(() => {
        capturedCallbacks?.onReady({
          callId: 'c-legacy',
          canAct: false,
          recorded: true,
          maxSecs: 900,
          provider: 'mock',
        })
        capturedCallbacks?.onPhase('listening')
      })
      expect(screen.queryByText(/Private call — not saved to the room/i)).toBeNull()

      // Modern hub explicitly sets `recorded: false` -> shows privacy notice.
      act(() => {
        capturedCallbacks?.onReady({
          callId: 'c-priv',
          canAct: false,
          recorded: false,
          maxSecs: 900,
          provider: 'mock',
        })
        capturedCallbacks?.onPhase('listening')
      })
      expect(screen.getByText(/Private call — not saved to the room/i)).toBeInTheDocument()

      // Trigger real VoiceSession.hangup() path (must not force hardcoded "Saving call summary…").
      ;(capturedSession as unknown as { transport: { sendText: (s: string) => void } }).transport = {
        sendText: vi.fn(),
      }
      act(() => {
        capturedSession?.hangup()
      })
      expect(screen.getByText('Ending call…')).toBeInTheDocument()
      expect(screen.queryByText(/Saving call summary/)).toBeNull()

      act(() => {
        capturedCallbacks?.onSummaryReady('', 'session duration limit reached')
      })
      expect(screen.getByText('Call reached the session time limit.')).toBeInTheDocument()
      expect(screen.queryByText(/Summary saved to the room/)).toBeNull()
      unmount()
    } finally {
      startSpy.mockRestore()
      isConnectedSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('call overlay keeps summary always on (no toggle button) and shows private-history notice for Discuss visitors', async () => {
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    const startSpy = vi.spyOn(VoiceSession.prototype, 'start').mockImplementation(async function (
      this: VoiceSession,
    ) {
      capturedCallbacks = (this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] }).cb
      return new Promise<void>(() => {})
    })
    const isConnectedSpy = vi.spyOn(VoiceSession.prototype, 'isConnected').mockReturnValue(true)
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    const interruptSpy = vi.spyOn(VoiceSession.prototype, 'interrupt').mockImplementation(() => {})
    try {
      const client = fakeClient({
        createVoiceTicket: vi.fn(async () => ({ ws_path: '/api/chambers/cham-a/voice?ticket=t' })),
      })
      useAppStore.setState({
        creds: visitorCreds,
        hubRole: 'invite',
        hubAccess: 'visitor',
        voiceEnabled: true,
        client,
        chambers: [makeChamber()],
      })
      useAppStore.getState().startCall('cham-a')
      const { unmount } = render(<CallOverlay chamberId="cham-a" />)

      act(() => {
        capturedCallbacks?.onReady({
          callId: 'c-priv-hist',
          canAct: false,
          recorded: true,
          privateHistory: true,
          maxSecs: 900,
          provider: 'mock',
        })
        capturedCallbacks?.onPhase('speaking')
      })

      expect(screen.queryByRole('button', { name: /Skip saving call summary/i })).toBeNull()
      expect(
        screen.getByText(/saved only to your own call history/i),
      ).toBeInTheDocument()

      // Tapping the center orb while speaking still triggers interrupt.
      await userEvent.click(screen.getByRole('button', { name: 'Interrupt agent' }))
      expect(interruptSpy).toHaveBeenCalledTimes(1)

      // Nonempty private visitor call ID on duration limit must say saved to
      // private call history, NEVER "Summary saved to the room".
      act(() => {
        capturedCallbacks?.onSummaryReady('call-vis-99', 'duration limit reached', true)
      })
      expect(screen.getByText(/Saved to your private call history/i)).toBeInTheDocument()
      expect(screen.queryByText(/Summary saved to the room/i)).toBeNull()
      unmount()
    } finally {
      startSpy.mockRestore()
      isConnectedSpy.mockRestore()
      disposeSpy.mockRestore()
      interruptSpy.mockRestore()
    }
  })

  test('self-calls render as "Voice call" and agent-initiated calls show their subject topic', async () => {
    const selfCall = makeCallSummary({
      id: 'outbox/call-self.md',
      timestamp: '2026-12-22T02:23:00',
      subject: 'Voice call with Owner (1m 10s)',
      body: 'Self call summary.',
      callMeta: {
        call_id: 'call-self',
        caller: 'Owner',
        duration_secs: 70,
        started_at: '2026-12-22T02:21:50',
      },
    })
    const agentCall = makeCallSummary({
      id: 'outbox/call-agent.md',
      timestamp: '2026-12-22T02:30:00',
      subject: 'Agent call: 6Li D1 accuracy report (2m 5s)',
      body: 'Agent callback summary.',
      callMeta: {
        call_id: 'call-agent',
        caller: 'Owner',
        duration_secs: 125,
        started_at: '2026-12-22T02:27:55',
      },
    })
    const client = fakeClient({
      getMessages: vi.fn(async () => [selfCall, agentCall]),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ agentRunning: true })],
    })

    render(<ConversationView chamberId="cham-a" />)
    const selfPill = await screen.findByRole('button', { name: 'Expand summary for Voice call' })
    expect(selfPill).toHaveTextContent('Voice call')
    expect(selfPill).not.toHaveTextContent('Owner')

    const topicPill = screen.getByRole('button', {
      name: 'Expand summary for 6Li D1 accuracy report',
    })
    expect(topicPill).toHaveTextContent('6Li D1 accuracy report')

    await userEvent.click(selfPill)
    await userEvent.click(screen.getByRole('button', { name: 'Follow up in Chat' }))
    expect(screen.getByRole('textbox')).toHaveValue('Re: Voice call (2026-12-22 02:21) — ')
  })

  test('Discuss visitor sees their own private call history in VisitorRoom and can open transcripts', async () => {
    const visitorCall: ChamberMessage = makeCallSummary({
      id: 'call-vis-1',
      subject: '',
      body: 'Discussed project design with the voice assistant.',
      callMeta: {
        call_id: 'call-vis-1',
        caller: visitorCreds.name,
        duration_secs: 95,
        started_at: '2026-12-22T02:35:00',
        transcript: 'call-vis-1',
      },
    })
    const chamberMyCalls = vi.fn(async () => [visitorCall])
    const fetchTextFor = vi.fn(async () => '# Transcript\n\n**Visitor**: Hello')
    const client = fakeClient({ chamberMyCalls, fetchTextFor })
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      hubCapabilities: { visitor_isolated: true, visitor_call_history: true },
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })

    const { unmount } = render(<ConversationView chamberId="cham-a" />)
    expect(screen.getByRole('button', { name: 'Refresh' })).toBeInTheDocument()
    const pill = await screen.findByRole('button', { name: 'Expand summary for Voice call' })
    expect(pill).toHaveTextContent('1m 35s')

    await userEvent.click(pill)
    expect(screen.getByText('Discussed project design with the voice assistant.')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Follow up in Chat' })).toBeNull()

    await userEvent.click(screen.getByRole('button', { name: 'Transcript' }))
    await waitFor(() =>
      expect(fetchTextFor).toHaveBeenCalledWith(
        'cham-a',
        '/api/chambers/cham-a/my-calls/call-vis-1/transcript',
      ),
    )
    expect(await screen.findByText(/Hello/)).toBeInTheDocument()
    unmount()

    // Older hub without `visitor_call_history` hides Refresh and skips `/my-calls`.
    const legacyMyCalls = vi.fn(async () => [])
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      hubCapabilities: { visitor_isolated: true },
      voiceEnabled: true,
      client: fakeClient({ chamberMyCalls: legacyMyCalls }),
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)
    expect(screen.queryByRole('button', { name: 'Refresh' })).toBeNull()
    expect(legacyMyCalls).not.toHaveBeenCalled()
  })

  test('compact call pill highlights TODOs, preserves focus on toggle, and Follow up in Chat uses date+time without auto-sending', async () => {
    const sendMessage = vi.fn(async () => {})
    const summaryWithTodos = makeCallSummary({
      timestamp: '2026-12-13T14:25:00',
      body: '**Voice call with Friend** (2m 15s)\n\n**New TODOs:**\n- [ ] #1 (2026-12-14T10:00) Verify grid convergence\n- [ ] #2 (2026-12-14T11:00) Check memory profile\n\n**Delegated to chamber agent:**\n- Run convergence sweep\n',
      callMeta: {
        call_id: 'call-123',
        caller: 'Friend',
        duration_secs: 135,
        started_at: '2026-12-13T14:20:00',
        created_todos_count: 2,
        delegated_tasks_count: 1,
        transcript: 'calls/20261213_Friend_call-123.md',
      },
    })
    const systemNotice: ChamberMessage = {
      id: 'outbox/sys-1.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'cryochamber',
      subject: 'Session note',
      body: 'Session #4 exited without sending a reply.\nRetrying automatically in 2 minutes.',
      timestamp: '2026-12-13T14:25:00',
      session: 4,
      isQuestion: false,
      kind: 'fallback',
    }
    const humanNamedCryochamber: ChamberMessage = {
      id: 'inbox/human-cryo.md',
      chamberId: 'cham-a',
      direction: 'inbox',
      sender: 'cryochamber',
      subject: '',
      body: 'Hello from a human with a quirky name',
      timestamp: '2026-12-13T14:26:00',
      session: null,
      isQuestion: false,
    }
    const shortAttachmentNotice: ChamberMessage = {
      id: 'outbox/sys-link.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'cryochamber',
      subject: '',
      body: 'See [report.pdf](/api/chambers/cham-a/files/report.pdf)',
      timestamp: '2026-12-13T14:27:00',
      session: null,
      isQuestion: false,
      kind: 'notice',
    }
    const client = fakeClient({
      sendMessage,
      getMessages: vi.fn(async () => [
        summaryWithTodos,
        systemNotice,
        humanNamedCryochamber,
        shortAttachmentNotice,
      ]),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ agentRunning: true })],
    })

    render(<ConversationView chamberId="cham-a" />)

    // Call pill shows duration + authoritative TODO + delegated counts while collapsed.
    const pill = await screen.findByRole('button', {
      name: /Expand summary for Voice call with Friend/i,
    })
    expect(pill).toHaveTextContent('2m 15s · 2 TODOs · 1 delegated')

    // Inbound message from a human named `cryochamber` stays a normal chat bubble.
    expect(screen.getByText('Hello from a human with a quirky name').closest('.bubble')).not.toBeNull()

    // System notice with a link remains expandable so attachments/links stay clickable.
    const sysBtns = screen.getAllByRole('button', { name: 'Expand system notice' })
    expect(sysBtns).toHaveLength(2)
    expect(sysBtns[0]).toHaveTextContent('Session #4 exited without sending a reply.')
    expect(screen.queryByText(/Retrying automatically in 2 minutes/)).toBeNull()
    await userEvent.click(sysBtns[0])
    expect(screen.getByText(/Retrying automatically in 2 minutes/)).toBeInTheDocument()

    // Focus moves smoothly to the collapse button on expand, and back to the pill on collapse.
    await userEvent.click(pill)
    const collapseBtn = screen.getByRole('button', { name: 'Collapse call summary' })
    expect(collapseBtn).toHaveFocus()
    await userEvent.click(collapseBtn)
    const repill = screen.getByRole('button', {
      name: /Expand summary for Voice call with Friend/i,
    })
    expect(repill).toHaveFocus()

    // Expand again and click "Follow up in Chat" -> opens composer with date+time editable draft, NEVER auto-sends.
    await userEvent.click(repill)
    await userEvent.click(screen.getByRole('button', { name: 'Follow up in Chat' }))
    const textbox = screen.getByRole('textbox')
    expect(textbox).toHaveValue(
      'Re: Call with Friend (2026-12-13 14:20; 2 TODOs already logged) — ',
    )
    expect(sendMessage).not.toHaveBeenCalled()
  })

  test('Workspace Calls tab lists calls newest-first, paginates directly past >100 cached messages, and shows retry on errors', async () => {
    const filler: ChamberMessage[] = Array.from({ length: 105 }, (_, i) => ({
      id: `outbox/f-${i}.md`,
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: '',
      body: `filler ${i}`,
      timestamp: `2026-12-13T11:${String(Math.floor(i / 60)).padStart(2, '0')}:${String(i % 60).padStart(2, '0')}`,
      session: null,
      isQuestion: false,
    }))
    const callOlder = makeCallSummary({
      id: 'outbox/call-old.md',
      timestamp: '2026-12-13T10:00:00',
      body: 'Older call summary text.',
      callMeta: {
        call_id: 'call-old',
        caller: 'Alice',
        duration_secs: 60,
        started_at: '2026-12-13T09:59:00',
      },
    })
    const callNewer = makeCallSummary({
      id: 'outbox/call-new.md',
      timestamp: '2026-12-13T16:45:00',
      body: 'Newer call summary text.\n\n### New TODOs\n- Discuss next sprint informally\n',
      callMeta: {
        call_id: 'call-new',
        caller: 'Bob',
        duration_secs: 180,
        started_at: '2026-12-13T16:42:00',
      },
    })
    const getMessagePage = vi.fn(async (_id: string, before?: string) =>
      before
        ? { messages: [callOlder], next: null }
        : { messages: [...filler, callNewer], next: 'cursor-older' },
    )
    const client = fakeClient({
      getMessagePage,
      chamberStatus: vi.fn(async () => ({
        running: true,
        agent_running: false,
        session: 2,
        agent: 'pi',
        config_agent: 'pi',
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
        project_dirs: [],
      })),
      chamberTodos: vi.fn(async () => []),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })

    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Bob')

    await userEvent.click(screen.getByRole('button', { name: /alpha status/i }))
    await userEvent.click(await screen.findByRole('tab', { name: 'Calls' }))

    const panel = screen.getByRole('tabpanel', { name: 'Calls' })
    expect(within(panel).getAllByRole('article')).toHaveLength(1)

    // Even with >100 cached messages (`firstVisible > 0`), "Load earlier calls"
    // fetches `cursor-older` directly from the hub instead of doing nothing.
    await userEvent.click(within(panel).getByRole('button', { name: 'Load earlier calls' }))
    await waitFor(() => expect(getMessagePage).toHaveBeenCalledWith('cham-a', 'cursor-older'))
    const cards = await within(panel).findAllByRole('article')
    expect(cards).toHaveLength(2)
    expect(cards[0]).toHaveTextContent('Newer call summary text.')
    expect(cards[1]).toHaveTextContent('Older call summary text.')

    // Unscheduled prose bullets without `#<id>` or `created_todos_count` must
    // NOT falsely claim "TODOs already logged" in the follow-up draft.
    await userEvent.click(within(cards[0]).getByRole('button', { name: 'Follow up in Chat' }))
    expect(screen.queryByRole('tabpanel', { name: 'Calls' })).toBeNull()
    expect(screen.getByRole('textbox')).toHaveValue('Re: Call with Bob (2026-12-13 16:42) — ')
  })

  test('saved Visitor invite startup race hides cached Chat, skips getMessagePage/getMessages, and discards stale cache on whoami', async () => {
    const getMessages = vi.fn(async () => [])
    const getMessagePage = vi.fn(async () => ({ messages: [], next: null }))
    // Seed cached internal dev messages before `setCreds` restores the saved invite.
    const staleMsg: ChamberMessage = {
      id: 'outbox/secret.md',
      chamberId: 'cham-a',
      direction: 'outbox',
      sender: 'agent',
      subject: '',
      body: 'SECRET INTERNAL DEV MESSAGE',
      timestamp: '2026-12-13T12:00:00',
      session: null,
      isQuestion: false,
    }
    act(() => {
      useAppStore.getState().setCreds(visitorCreds)
      useAppStore.setState({
        client: fakeClient({ getMessages, getMessagePage }),
        voiceEnabled: true,
        chambers: [makeChamber()],
        messagesByChamber: { 'cham-a': [staleMsg] },
      })
    })

    // While `whoami` has not resolved yet (`hubAccessPending === true`),
    // cached messages must NOT render, and neither history API may fire.
    render(<ConversationView chamberId="cham-a" />)
    expect(useAppStore.getState().hubAccessPending).toBe(true)
    expect(screen.queryByText('SECRET INTERNAL DEV MESSAGE')).toBeNull()
    expect(screen.queryByLabelText('Message')).toBeNull()
    expect(getMessages).not.toHaveBeenCalled()
    expect(getMessagePage).not.toHaveBeenCalled()

    // When `whoami` resolves as `visitor`, stale cached messages are purged,
    // chamber is NOT pruned/revoked, and the VisitorRoom renders cleanly.
    act(() => {
      useAppStore.getState().setHubAccess('visitor')
    })
    expect(await screen.findByRole('button', { name: 'Call alpha' })).toBeInTheDocument()
    expect(useAppStore.getState().messagesByChamber['cham-a']).toBeUndefined()
    expect(useAppStore.getState().chambers).toHaveLength(1)
    expect(getMessages).not.toHaveBeenCalled()
    expect(getMessagePage).not.toHaveBeenCalled()
  })

  test('Collaborator Workspace shows live worker status, active & future TODOs, and Calls without owner controls', async () => {
    const collabCreds: Credentials = { token: 'c', name: 'Partner', role: 'invite' }
    const chamberTodos = vi.fn(async () => [
      { id: 2, text: 'Run overnight sweep', done: false, claimed: false, at: '2026-12-23T02:00', created: '2026-12-22T00:00' },
      { id: 3, text: 'Refactor solver loop', done: false, claimed: true, at: '2026-12-22T01:00', created: '2026-12-22T00:00' },
      { id: 1, text: 'Bootstrap chamber', done: true, claimed: false, at: '2026-12-21T10:00', created: '2026-12-21T09:00' },
    ])
    const client = fakeClient({
      chamberTodos,
      getMessagePage: vi.fn(async () => ({ messages: [makeCallSummary()], next: null })),
    })
    useAppStore.setState({
      creds: collabCreds,
      selfName: collabCreds.name,
      hubRole: 'invite',
      hubAccess: 'collaborator',
      hubCapabilities: { visitor_isolated: true, collaborator_todos: true },
      voiceEnabled: true,
      client,
      chambers: [makeChamber({ running: true, agentRunning: true, session: 7, nextWakeDisplay: 'in 30 m' })],
    })

    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend')

    // Collaborator taps top status header, NEVER sees Invite, Settings, or a separate Workspace icon.
    expect(screen.queryByRole('button', { name: 'Invite' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Chamber settings' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Workspace' })).toBeNull()
    const statusBtn = screen.getByRole('button', { name: /alpha status/i })
    await userEvent.click(statusBtn)

    const dialog = await screen.findByRole('dialog', { name: 'alpha status' })
    expect(dialog).toHaveTextContent('Working')
    expect(dialog).toHaveTextContent('#7')
    expect(dialog).toHaveTextContent('in 30 m')

    // Todos tab shows claimed in-progress task first, then future scheduled TODO, plus collapsible history.
    expect(await within(dialog).findByText('Refactor solver loop')).toBeInTheDocument()
    const items = within(dialog).getAllByRole('listitem')
    expect(items[0]).toHaveTextContent('Refactor solver loop')
    expect(items[0]).toHaveTextContent('in progress')
    expect(items[1]).toHaveTextContent('Run overnight sweep')
    expect(within(dialog).getByText('History (1)')).toBeInTheDocument()

    // Collaborator has Todos and Calls tabs, never owner-only Feedback or Settings.
    expect(within(dialog).queryByRole('tab', { name: 'Feedback' })).toBeNull()
    await userEvent.click(within(dialog).getByRole('tab', { name: 'Calls' }))
    expect(within(dialog).getByText('Voice call with Friend')).toBeInTheDocument()
  })

  test('CallsTab shows loading, error+retry, and partial-pagination state instead of falsely saying empty', async () => {
    const getMessagePage = vi
      .fn()
      .mockRejectedValueOnce(new Error('network blip'))
      .mockResolvedValueOnce({ messages: [], next: 'cursor-1' })
      .mockResolvedValueOnce({ messages: [], next: null })
    const client = fakeClient({
      getMessagePage,
      chamberTodos: vi.fn(async () => []),
    })
    const collabCreds: Credentials = { token: 'c', name: 'Partner', role: 'invite' }
    useAppStore.setState({
      creds: collabCreds,
      selfName: collabCreds.name,
      hubRole: 'invite',
      hubAccess: 'collaborator',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })

    render(<ConversationView chamberId="cham-a" />)
    await screen.findByRole('alert')
    await userEvent.click(screen.getByRole('button', { name: /alpha status/i }))
    const dialog = await screen.findByRole('dialog', { name: 'alpha status' })
    await userEvent.click(within(dialog).getByRole('tab', { name: 'Calls' }))

    // Error state shows inline Retry inside Calls tab (NOT "No recorded calls yet.").
    expect(within(dialog).queryByText('No recorded calls yet.')).toBeNull()
    await userEvent.click(within(dialog).getByRole('button', { name: 'Try again' }))

    // Partial pagination (next cursor still exists) says "none in loaded" + Load earlier calls.
    expect(
      await within(dialog).findByText('No recorded calls in the messages loaded so far.'),
    ).toBeInTheDocument()
    await userEvent.click(within(dialog).getByRole('button', { name: 'Load earlier calls' }))

    // Only once history is exhausted cleanly does it say "No recorded calls yet.".
    expect(await within(dialog).findByText('No recorded calls yet.')).toBeInTheDocument()
  })

  test('ProjectsView shows clean Voice & feedback subtitle for Discuss visitor chambers', () => {
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      voiceEnabled: true,
      connection: 'live',
      chambersLoaded: true,
      chambers: [makeChamber()],
      messagesByChamber: {
        'cham-a': [makeCallSummary()],
      },
    })
    render(<ProjectsView />)
    expect(screen.getByText('Voice call & private feedback')).toBeInTheDocument()
    expect(screen.queryByText(/Discussed the gateway architecture/)).toBeNull()
  })

  test('switching from Visitor to Collaborator remounts Composer so private feedback does not leak into shared chat', async () => {
    const client = fakeClient({
      submitFeedback: vi.fn(async () => ({
        id: 'fb-1',
        author: 'Friend',
        text: 'secret',
        source: 'text' as const,
        status: 'open' as const,
        created: '2026-12-22T12:00:00',
      })),
    })
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)
    await userEvent.click(screen.getByRole('button', { name: 'Switch to keyboard' }))
    const fbInput = screen.getByLabelText('Leave feedback for the owner')
    await userEvent.type(fbInput, 'private draft text')

    act(() => {
      useAppStore.setState({ hubAccess: 'collaborator' })
    })

    // Shared chat must NOT inherit the unsent private feedback draft.
    expect(screen.queryByDisplayValue('private draft text')).toBeNull()
    const { draftKey } = await import('../lib/outbox')
    const { accountKey } = await import('../lib/account')
    expect(localStorage.getItem(draftKey(accountKey(visitorCreds), 'cham-a'))).toBeNull()
  })

  test('visitor feedback uses the hub-returned created timestamp for stream ordering', async () => {
    const client = fakeClient({
      chamberMyCalls: vi.fn(async () => [
        makeCallSummary({
          id: 'call-earlier',
          timestamp: '2026-12-22T01:00:00',
          body: 'Earlier call summary',
        }),
        makeCallSummary({
          id: 'call-later',
          timestamp: '2026-12-22T03:00:00',
          body: 'Later call summary',
        }),
      ]),
      submitFeedback: vi.fn(async () => ({
        id: 'fb-mid',
        author: 'Friend',
        text: 'Middle feedback',
        source: 'text' as const,
        status: 'open' as const,
        created: '2026-12-22T02:00:00',
      })),
    })
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      hubCapabilities: { visitor_isolated: true, visitor_call_history: true },
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)
    await screen.findByText('Voice call with Friend', { selector: 'span' }).catch(() => {})
    await waitFor(() => expect(client.chamberMyCalls).toHaveBeenCalled())

    await userEvent.click(screen.getByRole('button', { name: 'Switch to keyboard' }))
    await userEvent.type(screen.getByLabelText('Leave feedback for the owner'), 'Middle feedback')
    await userEvent.click(screen.getByRole('button', { name: 'Send feedback' }))
    expect(await screen.findByText('Middle feedback')).toBeInTheDocument()

    // Ensure DOM order matches hub timestamps: 01:00 call -> 02:00 feedback -> 03:00 call.
    const fbEl = screen.getByText('Middle feedback')
    const pillButtons = screen.getAllByRole('button', { name: /Expand summary/i })
    expect(pillButtons).toHaveLength(2)
    expect(pillButtons[0].compareDocumentPosition(fbEl) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
    expect(fbEl.compareDocumentPosition(pillButtons[1]) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy()
  })

  test('visitor without submitFeedback keeps attachments disabled', () => {
    const client = fakeClient({ submitFeedback: undefined })
    useAppStore.setState({
      creds: visitorCreds,
      selfName: visitorCreds.name,
      hubRole: 'invite',
      hubAccess: 'visitor',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<ConversationView chamberId="cham-a" />)
    expect(screen.queryByRole('button', { name: 'Attach file' })).toBeNull()
    expect(screen.queryByRole('button', { name: 'Switch to keyboard' })).toBeNull()
  })

  test('ProjectsView renders unavailable quick-call warning outside projects-scroll', async () => {
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: false,
      connection: 'live',
      chambersLoaded: true,
      chambers: [makeChamber()],
    })
    const { container } = render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: 'Call alpha' }))
    const alert = await screen.findByRole('alert')
    const scrollEl = container.querySelector('.projects-scroll')!
    expect(scrollEl.contains(alert)).toBe(false)
  })
})

describe('CallOverlay audio output switching', () => {
  const originalAudioCtx = window.AudioContext
  const originalAudioWorkletNode = (window as unknown as { AudioWorkletNode?: unknown }).AudioWorkletNode
  const originalMediaDevices = navigator.mediaDevices
  const originalUa = navigator.userAgent

  function setupMockCallAudio(opts: {
    devices?: Array<{ deviceId: string; kind: MediaDeviceKind; label: string }>
    setSinkId?: ReturnType<typeof vi.fn>
  }) {
    const setSinkId = opts.setSinkId ?? vi.fn(async () => {})
    const devices = opts.devices ?? []

    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: {
        getUserMedia: vi.fn(async () => ({ getTracks: () => [{ stop: vi.fn() }] })),
        enumerateDevices: vi.fn(async () => devices),
        addEventListener: vi.fn(),
        removeEventListener: vi.fn(),
      },
    })

    class FakeAudioContext {
      state = 'running'
      destination = {}
      audioWorklet = { addModule: vi.fn(async () => {}) }
      setSinkId = opts.devices ? setSinkId : undefined
      createMediaStreamSource = vi.fn(() => ({ connect: vi.fn() }))
      createGain = vi.fn(() => ({ gain: { value: 1 }, connect: vi.fn() }))
      resume = vi.fn(async () => {})
      close = vi.fn(async () => {})
    }
    ;(window as unknown as { AudioContext: unknown }).AudioContext = FakeAudioContext
    ;(window as unknown as { AudioWorkletNode: unknown }).AudioWorkletNode = class {
      port = { onmessage: null, postMessage: vi.fn() }
      connect = vi.fn()
      disconnect = vi.fn()
    }
    return { setSinkId }
  }

  afterEach(() => {
    ;(window as unknown as { AudioContext: unknown }).AudioContext = originalAudioCtx
    ;(window as unknown as { AudioWorkletNode: unknown }).AudioWorkletNode = originalAudioWorkletNode
    Object.defineProperty(navigator, 'mediaDevices', {
      configurable: true,
      value: originalMediaDevices,
    })
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: originalUa,
    })
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
    delete (window as unknown as { __TAURI__?: unknown }).__TAURI__
  })

  test('hides audio output button when setSinkId and native Android bridge are unavailable', async () => {
    setupMockCallAudio({})
    const client = fakeClient({
      createVoiceTicket: vi.fn(async () => {
        throw new Error('stop after audio init')
      }),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<CallOverlay chamberId="cham-a" />)
    await screen.findByRole('alert')
    expect(screen.queryByRole('button', { name: /audio output/i })).toBeNull()
    expect(screen.queryByRole('button', { name: /switch to speaker/i })).toBeNull()
  })

  test('desktop Web opens audio output drawer, switches sink, and closes on Escape before confirmEnd', async () => {
    const { setSinkId } = setupMockCallAudio({
      devices: [
        { deviceId: 'default', kind: 'audiooutput', label: 'Default - Speakers' },
        { deviceId: 'airpods', kind: 'audiooutput', label: 'AirPods Pro' },
      ],
    })
    const client = fakeClient({
      createVoiceTicket: () => new Promise(() => {}),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<CallOverlay chamberId="cham-a" />)

    const outputBtn = await screen.findByRole('button', { name: 'Choose audio output device' })
    await userEvent.click(outputBtn)

    const drawer = await screen.findByRole('region', { name: 'Audio output devices' })
    expect(within(drawer).getByRole('radio', { name: 'Default - Speakers' })).toHaveAttribute(
      'aria-checked',
      'true',
    )
    expect(within(drawer).getByRole('radio', { name: 'AirPods Pro' })).toHaveAttribute(
      'aria-checked',
      'false',
    )

    // Escape closes the audio output drawer without showing "End this voice call?".
    await userEvent.keyboard('{Escape}')
    expect(screen.queryByRole('region', { name: 'Audio output devices' })).toBeNull()
    expect(screen.queryByText('End this voice call?')).toBeNull()

    // Reopen and select AirPods Pro.
    await userEvent.click(outputBtn)
    await userEvent.click(screen.getByRole('radio', { name: 'AirPods Pro' }))
    await waitFor(() => expect(setSinkId).toHaveBeenCalledWith('airpods'))
    expect(screen.queryByRole('region', { name: 'Audio output devices' })).toBeNull()
  })

  test('Android Tauri toggles directly between Earpiece and Speaker when 2 routes exist', async () => {
    setupMockCallAudio({})
    let activeId = 'android:1'
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'prepare_call_audio' || cmd === 'list_audio_outputs') {
        return {
          supported: true,
          devices: [
            { id: 'android:1', label: '', kind: 'earpiece' },
            { id: 'android:2', label: '', kind: 'speaker' },
          ],
          activeId,
          needsBluetoothPermission: false,
        }
      }
      if (cmd === 'set_audio_output') {
        activeId = String(args?.deviceId ?? activeId)
        return {
          supported: true,
          devices: [
            { id: 'android:1', label: '', kind: 'earpiece' },
            { id: 'android:2', label: '', kind: 'speaker' },
          ],
          activeId,
          needsBluetoothPermission: false,
        }
      }
      return null
    })
    ;(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {}
    ;(window as unknown as { __TAURI__: unknown }).__TAURI__ = { core: { invoke } }
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36',
    })

    const client = fakeClient({
      createVoiceTicket: () => new Promise(() => {}),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<CallOverlay chamberId="cham-a" />)

    const toggleBtn = await screen.findByRole('button', { name: 'Switch to speaker' })
    expect(toggleBtn).toHaveAttribute('aria-pressed', 'false')

    await userEvent.click(toggleBtn)
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('set_audio_output', { deviceId: 'android:2' }),
    )
    const speakerActiveBtn = await screen.findByRole('button', { name: 'Switch to earpiece' })
    expect(speakerActiveBtn).toHaveAttribute('aria-pressed', 'true')
    expect(speakerActiveBtn.className).toContain('is-active')
  })

  test.each([
    'headset available',
    'disconnected during prompt',
    'permission denied',
  ])('Android Bluetooth permission refresh preserves the route when %s', async (scenario) => {
    setupMockCallAudio({})
    let hasBtPerm = false
    let headsetPresent = true
    let activeId = 'android:1'
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'list_audio_outputs' && args?.requestBluetoothPermission) {
        hasBtPerm = scenario !== 'permission denied'
        headsetPresent = scenario !== 'disconnected during prompt'
      }
      if (cmd === 'set_audio_output') activeId = String(args?.deviceId)
      if (!['prepare_call_audio', 'list_audio_outputs', 'set_audio_output'].includes(cmd)) return null
      const devices = [
        { id: 'android:1', label: '', kind: 'earpiece' },
        { id: 'android:2', label: '', kind: 'speaker' },
      ]
      if (hasBtPerm && headsetPresent) {
        devices.push({ id: 'android:9', label: 'Pixel Buds Pro', kind: 'bluetooth' })
      }
      return {
        supported: true,
        devices,
        activeId,
        needsBluetoothPermission: !hasBtPerm && headsetPresent,
      }
    })
    ;(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {}
    ;(window as unknown as { __TAURI__: unknown }).__TAURI__ = { core: { invoke } }
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: 'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36',
    })

    const client = fakeClient({
      createVoiceTicket: () => new Promise(() => {}),
    })
    useAppStore.setState({
      creds: ownerCreds,
      selfName: ownerCreds.name,
      hubRole: 'owner',
      hubAccess: 'owner',
      voiceEnabled: true,
      client,
      chambers: [makeChamber()],
    })
    render(<CallOverlay chamberId="cham-a" />)

    const outputBtn = await screen.findByRole('button', { name: 'Choose audio output device' })
    await userEvent.click(outputBtn)

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('list_audio_outputs', {
        requestBluetoothPermission: true,
      }),
    )
    await screen.findByRole('region', { name: 'Audio output devices' })
    expect(invoke).not.toHaveBeenCalledWith('set_audio_output', expect.anything())
    if (scenario === 'permission denied') {
      await userEvent.click(outputBtn)
      await userEvent.click(outputBtn)
      expect(invoke.mock.calls.filter(([, args]) => args?.requestBluetoothPermission)).toHaveLength(1)
      expect(invoke).not.toHaveBeenCalledWith('set_audio_output', expect.anything())
    }
    const drawer = await screen.findByRole('region', { name: 'Audio output devices' })
    if (scenario !== 'headset available') {
      expect(within(drawer).queryByRole('radio', { name: 'Pixel Buds Pro' })).toBeNull()
      expect(within(drawer).getByRole('radio', { name: 'Earpiece' })).toHaveAttribute('aria-checked', 'true')
      await userEvent.click(within(drawer).getByRole('radio', { name: 'Speaker' }))
      await waitFor(() =>
        expect(invoke).toHaveBeenCalledWith('set_audio_output', { deviceId: 'android:2' }),
      )
      return
    }
    expect(within(drawer).getByRole('radio', { name: 'Pixel Buds Pro' })).toBeInTheDocument()
    expect(within(drawer).getByRole('radio', { name: 'Earpiece' })).toBeInTheDocument()
    expect(within(drawer).getByRole('radio', { name: 'Speaker' })).toBeInTheDocument()

    await userEvent.click(within(drawer).getByRole('radio', { name: 'Pixel Buds Pro' }))
    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('set_audio_output', { deviceId: 'android:9' }),
    )
    expect(screen.queryByRole('region', { name: 'Audio output devices' })).toBeNull()

    // Android changes the route itself when the active headset disconnects.
    headsetPresent = false
    activeId = 'android:1'
    act(() => { window.dispatchEvent(new Event('cryo:audio-outputs-changed')) })
    expect(await screen.findByRole('button', { name: 'Switch to speaker' })).toHaveAttribute('aria-pressed', 'false')
    expect(invoke).toHaveBeenCalledWith('list_audio_outputs', { requestBluetoothPermission: false })
    expect(invoke.mock.calls.filter(([cmd]) => cmd === 'set_audio_output')).toHaveLength(1)
  })
})

describe('Multi-voice-agent language matching & switching', () => {
  const polyglotAgents = [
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

  test('ConversationView hides Voice model from the bottom dock and exposes per-chamber Agent settings from the top header (Owner + Discuss Visitor)', async () => {
    const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US'])
    try {
      const chamberStatus = vi.fn(async () => ({
        running: true,
        agent_running: false,
        session: 1,
        agent: 'pi',
        config_agent: 'pi',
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
      }))
      const client = fakeClient({
        getMessages: vi.fn(async () => []),
        getMessagePage: vi.fn(async () => ({ messages: [], next: null })),
        chamberStatus,
        chamberTodos: vi.fn(async () => []),
      })
      const chamA = makeChamber({ id: 'cham-a', name: 'alpha' })
      const chamB = makeChamber({ id: 'cham-b', name: 'beta' })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
        client,
        chambers: [chamA, chamB],
        messagesByChamber: { 'cham-a': [], 'cham-b': [] },
        loadedChambers: ['cham-a', 'cham-b'],
      })

      const { rerender, unmount } = render(<ConversationView chamberId="cham-a" />)

      // Bottom Voice Dock stays uncluttered — no inline Voice agent picker button.
      expect(screen.queryByRole('button', { name: /Voice agent:/i })).toBeNull()

      // Tapping Top Status header opens ChamberStatusSheet with collapsible Agent settings.
      await userEvent.click(screen.getByRole('button', { name: /alpha status/i }))
      await userEvent.click(await screen.findByText('Agent settings'))
      const selectA = screen.getByRole('combobox', { name: 'Voice model' })
      expect(selectA).toHaveValue('')
      expect(selectA).toHaveTextContent('Auto (Jennifer)')

      await userEvent.selectOptions(selectA, 'doubao-zh')
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('doubao-zh')
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-b']).toBeUndefined()
      await userEvent.click(screen.getByRole('button', { name: 'Close' }))

      // A second chamber on the same hub stays on Auto independently.
      rerender(<ConversationView chamberId="cham-b" />)
      await userEvent.click(screen.getByRole('button', { name: /beta status/i }))
      await userEvent.click(await screen.findByText('Agent settings'))
      expect(screen.getByRole('combobox', { name: 'Voice model' })).toHaveValue('')
      unmount()

      // Discuss Visitor gets a minimal Agent settings sheet with ONLY Voice model (zero GET /status or Todos).
      chamberStatus.mockClear()
      useAppStore.setState({
        creds: { token: 'v', name: 'Guest', role: 'invite' },
        selfName: 'Guest',
        hubRole: 'invite',
        hubAccess: 'visitor',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
      })
      render(<ConversationView chamberId="cham-a" />)
      await userEvent.click(screen.getByRole('button', { name: 'alpha agent settings' }))
      const visitorSelect = screen.getByRole('combobox', { name: 'Voice model' })
      expect(visitorSelect).toHaveValue('doubao-zh')
      await userEvent.selectOptions(visitorSelect, 'qwen-en')
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('qwen-en')
      expect(screen.queryByRole('tab', { name: 'Todos' })).toBeNull()
      expect(screen.queryByRole('combobox', { name: 'Worker agent' })).toBeNull()
      expect(chamberStatus).not.toHaveBeenCalled()
    } finally {
      langSpy.mockRestore()
    }
  })

  test('CallOverlay omits in-call switcher UI, dials language-matched agentId, and applies Settings updates cleanly', async () => {
    const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US'])
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    const startSpy = vi
      .spyOn(VoiceSession.prototype, 'start')
      .mockImplementation(async function (this: VoiceSession, resolveWsUrl) {
        capturedCallbacks = (
          this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] }
        ).cb
        if (typeof resolveWsUrl === 'function') await resolveWsUrl()
      })
    const isConnectedSpy = vi.spyOn(VoiceSession.prototype, 'isConnected').mockReturnValue(true)
    const switchAgentSpy = vi.spyOn(VoiceSession.prototype, 'switchAgent').mockReturnValue(true)
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})

    try {
      const createVoiceTicket = vi.fn(async () => ({
        ticket: 't',
        expires_in: 30,
        ws_path: '/api/chambers/cham-a/voice?ticket=t',
        access: 'owner' as const,
        can_act: true,
        max_secs: null,
        agent: polyglotAgents[1],
        voice_agents: polyglotAgents,
      }))
      const client = fakeClient({ createVoiceTicket })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
        client,
        chambers: [makeChamber()],
      })

      render(<CallOverlay chamberId="cham-a" />)

      await waitFor(() =>
        expect(createVoiceTicket).toHaveBeenCalledWith('cham-a', { agentId: 'qwen-en' }),
      )

      act(() => {
        capturedCallbacks?.onReady({
          callId: 'c1',
          canAct: true,
          recorded: true,
          maxSecs: null,
          provider: 'qwen-omni-realtime',
          agent: polyglotAgents[1],
          voiceAgents: polyglotAgents,
        })
        capturedCallbacks?.onPhase('listening')
      })

      // Active call header has no voice agent switcher button.
      expect(screen.queryByRole('button', { name: /Switch voice agent/i })).toBeNull()

      // Changing Voice model from Agent settings while the call is active applies smoothly without redialing.
      act(() => {
        useAppStore.getState().setVoiceAgentPref('cham-a', 'doubao-zh')
      })

      await waitFor(() => expect(switchAgentSpy).toHaveBeenCalledWith('doubao-zh'))
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('doubao-zh')
      expect(createVoiceTicket).toHaveBeenCalledTimes(1)
    } finally {
      langSpy.mockRestore()
      startSpy.mockRestore()
      isConnectedSpy.mockRestore()
      switchAgentSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('CallOverlay retries with newly selected voice agent when Settings changes it on an error screen', async () => {
    let callCount = 0
    const startSpy = vi
      .spyOn(VoiceSession.prototype, 'start')
      .mockImplementation(async (resolveWsUrl) => {
        if (typeof resolveWsUrl === 'function') await resolveWsUrl()
        callCount += 1
        if (callCount === 1) throw new Error('Doubao unavailable')
      })
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['zh-CN'])

    try {
      const createVoiceTicket = vi.fn(async () => ({
        ticket: 't',
        expires_in: 30,
        ws_path: '/api/chambers/cham-a/voice?ticket=t',
        access: 'owner' as const,
        can_act: true,
        max_secs: null,
      }))
      const client = fakeClient({ createVoiceTicket })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
        client,
        chambers: [makeChamber()],
      })

      render(<CallOverlay chamberId="cham-a" />)
      expect(await screen.findByText('Doubao unavailable')).toBeInTheDocument()
      expect(createVoiceTicket).toHaveBeenCalledWith('cham-a', { agentId: 'doubao-zh' })
      expect(screen.queryByRole('button', { name: /Switch voice agent/i })).toBeNull()

      // Updating preference from Agent settings retries with qwen-en.
      act(() => {
        useAppStore.getState().setVoiceAgentPref('cham-a', 'qwen-en')
      })

      await waitFor(() =>
        expect(createVoiceTicket).toHaveBeenNthCalledWith(2, 'cham-a', { agentId: 'qwen-en' }),
      )
    } finally {
      langSpy.mockRestore()
      startSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('CallOverlay refreshes stale agent catalog on 400 ticket rejection and retries automatically', async () => {
    const startSpy = vi
      .spyOn(VoiceSession.prototype, 'start')
      .mockImplementation(async (resolveWsUrl) => {
        if (typeof resolveWsUrl === 'function') await resolveWsUrl()
      })
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US'])

    try {
      const replacementCatalog = [
        {
          id: 'qwen-global',
          name: 'Chelsie',
          provider: 'qwen-omni-realtime',
          languages: ['en', 'zh'],
          default: true,
        },
      ]
      let attempts = 0
      const createVoiceTicket = vi.fn(async () => {
        attempts += 1
        if (attempts === 1) {
          throw new ApiError(400, "Unknown voice agent 'qwen-en'", true, {
            error: "Unknown voice agent 'qwen-en'",
            voice_agents: replacementCatalog,
          })
        }
        return {
          ticket: 't2',
          expires_in: 30,
          ws_path: '/api/chambers/cham-a/voice?ticket=t2',
          access: 'owner' as const,
          can_act: true,
          max_secs: null,
          agent: replacementCatalog[0],
          voice_agents: replacementCatalog,
        }
      })
      const client = fakeClient({ createVoiceTicket })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
        voiceAgentPrefByChamber: { 'cham-a': 'qwen-en' },
        client,
        chambers: [makeChamber()],
      })

      render(<CallOverlay chamberId="cham-a" />)

      await waitFor(() => expect(createVoiceTicket).toHaveBeenCalledTimes(2))
      expect(createVoiceTicket).toHaveBeenNthCalledWith(1, 'cham-a', { agentId: 'qwen-en' })
      // Stale preference was cleared and retry dialed the hub's fresh single agent without obsolete ID.
      expect(createVoiceTicket).toHaveBeenNthCalledWith(2, 'cham-a', undefined)
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('')
      expect(useAppStore.getState().voiceAgents).toEqual(replacementCatalog)
    } finally {
      langSpy.mockRestore()
      startSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('CallOverlay queues Settings voice agent switch made while connecting and restores saved preference on warning rejection', async () => {
    const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US'])
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    let resolveTicket!: (v: {
      ticket: string
      expires_in: number
      ws_path: string
      access: 'owner'
      can_act: boolean
      max_secs: null
      agent: (typeof polyglotAgents)[number]
      voice_agents: typeof polyglotAgents
    }) => void
    let connected = false
    const startSpy = vi
      .spyOn(VoiceSession.prototype, 'start')
      .mockImplementation(async function (this: VoiceSession, resolveWsUrl) {
        capturedCallbacks = (
          this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] }
        ).cb
        if (typeof resolveWsUrl === 'function') await resolveWsUrl()
        connected = true
      })
    const isConnectedSpy = vi
      .spyOn(VoiceSession.prototype, 'isConnected')
      .mockImplementation(() => connected)
    const switchAgentSpy = vi.spyOn(VoiceSession.prototype, 'switchAgent').mockReturnValue(true)
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})

    try {
      const createVoiceTicket = vi.fn(
        () =>
          new Promise<{
            ticket: string
            expires_in: number
            ws_path: string
            access: 'owner'
            can_act: boolean
            max_secs: null
            agent: (typeof polyglotAgents)[number]
            voice_agents: typeof polyglotAgents
          }>((resolve) => {
            resolveTicket = resolve
          }),
      )
      const client = fakeClient({ createVoiceTicket })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
        voiceAgentPrefByChamber: { 'cham-a': '' },
        client,
        chambers: [makeChamber()],
      })

      render(<CallOverlay chamberId="cham-a" />)
      await waitFor(() => expect(createVoiceTicket).toHaveBeenCalledTimes(1))

      // Preference changed in Agent settings BEFORE the initial ticket finishes and BEFORE transport opens.
      act(() => {
        useAppStore.getState().setVoiceAgentPref('cham-a', 'doubao-zh')
      })

      expect(switchAgentSpy).not.toHaveBeenCalled()
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('doubao-zh')

      // Initial ticket returns Jennifer and transport opens -> queued switch dispatches immediately.
      await act(async () => {
        resolveTicket({
          ticket: 't',
          expires_in: 30,
          ws_path: '/api/chambers/cham-a/voice?ticket=t',
          access: 'owner',
          can_act: true,
          max_secs: null,
          agent: polyglotAgents[1],
          voice_agents: polyglotAgents,
        })
      })

      await waitFor(() => expect(switchAgentSpy).toHaveBeenCalledWith('doubao-zh'))

      // If the hub rejects the switch with a warning, saved Auto pref restores cleanly without looping.
      act(() => {
        capturedCallbacks?.onWarning("Could not switch voice agent: Unknown voice agent 'doubao-zh'")
      })
      expect(useAppStore.getState().voiceAgentPrefByChamber['cham-a']).toBe('')
      expect(switchAgentSpy).toHaveBeenCalledTimes(1)
    } finally {
      langSpy.mockRestore()
      startSpy.mockRestore()
      isConnectedSpy.mockRestore()
      switchAgentSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('CallOverlay resolves live switches against refreshed store voiceAgents and ignores passive localStorage writes from other tabs', async () => {
    const langSpy = vi.spyOn(navigator, 'languages', 'get').mockReturnValue(['en-US'])
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    let failInitial = true
    const startSpy = vi
      .spyOn(VoiceSession.prototype, 'start')
      .mockImplementation(async function (this: VoiceSession, resolveWsUrl) {
        capturedCallbacks = (
          this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] }
        ).cb
        if (typeof resolveWsUrl === 'function') await resolveWsUrl()
        if (failInitial) throw new Error('temporary failure')
      })
    const isConnectedSpy = vi.spyOn(VoiceSession.prototype, 'isConnected').mockReturnValue(true)
    const switchAgentSpy = vi.spyOn(VoiceSession.prototype, 'switchAgent').mockReturnValue(true)
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})

    try {
      const createVoiceTicket = vi.fn(async () => ({
        ticket: 't',
        expires_in: 30,
        ws_path: '/api/chambers/cham-a/voice?ticket=t',
        access: 'owner' as const,
        can_act: true,
        max_secs: null,
        agent: polyglotAgents[1],
        voice_agents: polyglotAgents,
      }))
      const client = fakeClient({ createVoiceTicket })
      useAppStore.setState({
        creds: ownerCreds,
        selfName: ownerCreds.name,
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        voiceAgents: polyglotAgents,
        client,
        chambers: [makeChamber()],
      })

      const { unmount } = render(<CallOverlay chamberId="cham-a" />)
      expect(await screen.findByText('temporary failure')).toBeInTheDocument()
      expect(startSpy).toHaveBeenCalledTimes(1)

      // Passive localStorage mutation from another tab + unrelated store notification must NOT redial.
      localStorage.setItem('agent-console.voice-agent.chamber.cham-a', 'doubao-zh')
      act(() => {
        useAppStore.getState().setConnection('live')
      })
      expect(startSpy).toHaveBeenCalledTimes(1)
      unmount()

      // When whoami refreshes the store catalog with a newly added agent during a live call,
      // selecting it switches directly to the new agent rather than falling back to Auto.
      failInitial = false
      render(<CallOverlay chamberId="cham-a" />)
      await waitFor(() => expect(createVoiceTicket).toHaveBeenCalledTimes(2))
      act(() => {
        capturedCallbacks?.onReady({
          callId: 'c2',
          canAct: true,
          recorded: true,
          maxSecs: null,
          provider: 'qwen-omni-realtime',
          agent: polyglotAgents[1],
          voiceAgents: polyglotAgents,
        })
        capturedCallbacks?.onPhase('listening')
      })

      const newAgent = {
        id: 'qwen-ja',
        name: 'Haruka',
        provider: 'qwen-omni-realtime',
        languages: ['ja'],
        default: false,
      }
      act(() => {
        useAppStore.getState().setVoiceAgents([...polyglotAgents, newAgent])
      })
      act(() => {
        useAppStore.getState().setVoiceAgentPref('cham-a', 'qwen-ja')
      })
      await waitFor(() => expect(switchAgentSpy).toHaveBeenCalledWith('qwen-ja'))
    } finally {
      langSpy.mockRestore()
      startSpy.mockRestore()
      isConnectedSpy.mockRestore()
      switchAgentSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })
})
