import { act, render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { describe, expect, test, vi } from 'vitest'
import {
  applyLanguage,
  applyStoredLanguage,
  getLanguagePref,
  getLocale,
  LANGUAGE_KEY,
  readLanguagePref,
  resetLanguage,
  resolveLocale,
  t,
  translateKnownNotice,
  useI18n,
} from './i18n'
import { en, zh, type MessageKey } from './messages'
import { listTimeLabel, previewText, relativeTimeLabel, separatorLabel } from './format'
import { HUB_LOAD_ERROR } from './appBoot'
import { INVALID_INVITE_REASON, MALFORMED_INVITE_REASON } from './hubSignIn'
import {
  ACCESS_REVOKED_NOTICE,
  AUTH_LOGOUT_REASON,
  resetAppStore,
  useAppStore,
} from '../store/appStore'
import { HubClient } from '../api/hubClient'
import { makeHubAccount, MemoryHubsBackend } from '../store/hubs'
import { VoiceSession } from './voiceSession'
import { SettingsSheet } from '../views/SettingsSheet'
import { LoginView } from '../views/LoginView'
import { ProjectsView } from '../views/ProjectsView'
import { ConversationView } from '../views/ConversationView'
import { CallOverlay } from '../views/CallOverlay'
import { REJECTED_TOKEN_ERROR } from '../views/AddHubView'
import { OPEN_MODE_MESSAGE } from '../views/InviteSheet'
import { ChamberStatusSheet } from '../views/ControlsSheet'
import { MessageBody } from '../components/MessageBody'

function extractPlaceholders(s: string): string[] {
  return Array.from(s.matchAll(/\{([a-zA-Z0-9_]+)\}/g), (m) => m[1]).sort()
}

describe('i18n dictionary integrity', () => {
  test('en and zh have identical keys, non-empty values, and matching placeholders', () => {
    const enKeys = Object.keys(en).sort() as MessageKey[]
    const zhKeys = Object.keys(zh).sort() as MessageKey[]
    expect(zhKeys).toEqual(enKeys)

    for (const key of enKeys) {
      expect(en[key].trim().length, `empty en value for ${key}`).toBeGreaterThan(0)
      expect(zh[key].trim().length, `empty zh value for ${key}`).toBeGreaterThan(0)
      expect(extractPlaceholders(zh[key]), `placeholder mismatch for ${key}`).toEqual(
        extractPlaceholders(en[key]),
      )
    }
  })
})

describe('locale resolution and persistence', () => {
  test('resolveLocale honors explicit preference and picks first supported OS language', () => {
    expect(resolveLocale('zh', ['en-US'])).toBe('zh')
    expect(resolveLocale('en', ['zh-CN'])).toBe('en')
    expect(resolveLocale('', ['zh-CN'])).toBe('zh')
    expect(resolveLocale('', ['zh-Hant-TW', 'en-US'])).toBe('zh')
    expect(resolveLocale('', ['en-US', 'zh-CN'])).toBe('en')
    expect(resolveLocale('', ['fr-FR', 'zh-SG'])).toBe('zh')
    expect(resolveLocale('', ['ja-JP', 'de-DE'])).toBe('en')
    expect(resolveLocale('', [])).toBe('en')
  })

  test('applyLanguage persists preference and syncs document.documentElement.lang', () => {
    applyLanguage('zh')
    expect(readLanguagePref()).toBe('zh')
    expect(getLanguagePref()).toBe('zh')
    expect(getLocale()).toBe('zh')
    expect(localStorage.getItem(LANGUAGE_KEY)).toBe('zh')
    expect(document.documentElement.lang).toBe('zh-CN')

    applyLanguage('en')
    expect(getLocale()).toBe('en')
    expect(document.documentElement.lang).toBe('en')

    applyLanguage('')
    expect(localStorage.getItem(LANGUAGE_KEY)).toBeNull()
    expect(readLanguagePref()).toBe('')
    applyStoredLanguage()
    expect(getLocale()).toBe('en')
  })

  test('languagechange updates Auto mode live and does not override explicit preference', () => {
    const languagesSpy = vi.spyOn(navigator, 'languages', 'get')
    try {
      languagesSpy.mockReturnValue(['en-US'])
      applyLanguage('')
      expect(getLocale()).toBe('en')

      languagesSpy.mockReturnValue(['zh-CN'])
      window.dispatchEvent(new Event('languagechange'))
      expect(getLocale()).toBe('zh')
      expect(document.documentElement.lang).toBe('zh-CN')

      // Explicit preference stays pinned across OS language changes.
      applyLanguage('en')
      expect(getLocale()).toBe('en')
      languagesSpy.mockReturnValue(['zh-TW'])
      window.dispatchEvent(new Event('languagechange'))
      expect(getLocale()).toBe('en')
      expect(document.documentElement.lang).toBe('en')
    } finally {
      languagesSpy.mockRestore()
      resetLanguage()
    }
  })

  test('interpolates variables, translates exact store/voice/push notices, and is prototype-safe', () => {
    expect(t('projects.owned', { count: 4 }, 'en')).toBe('Owned (4)')
    expect(t('projects.owned', { count: 4 }, 'zh')).toBe('我拥有的 (4)')

    // Prototype-property lookups must pass through untouched.
    expect(translateKnownNotice('toString', 'zh')).toBe('toString')
    expect(translateKnownNotice('constructor', 'zh')).toBe('constructor')
    expect(translateKnownNotice('__proto__', 'zh')).toBe('__proto__')
    expect(translateKnownNotice('Custom hub message', 'zh')).toBe('Custom hub message')

    // Exact real sentinel constants across boot/auth/store/views.
    expect(translateKnownNotice(AUTH_LOGOUT_REASON, 'zh')).toBe(zh['notice.sessionInvalid'])
    expect(translateKnownNotice(ACCESS_REVOKED_NOTICE, 'zh')).toBe(zh['notice.accessRevoked'])
    expect(translateKnownNotice(INVALID_INVITE_REASON, 'zh')).toBe(zh['notice.invalidInvite'])
    expect(translateKnownNotice(MALFORMED_INVITE_REASON, 'zh')).toBe(zh['notice.malformedInvite'])
    expect(translateKnownNotice(HUB_LOAD_ERROR, 'zh')).toBe(zh['notice.hubLoadError'])
    expect(translateKnownNotice(REJECTED_TOKEN_ERROR, 'zh')).toBe(zh['notice.rejectedToken'])
    expect(translateKnownNotice(OPEN_MODE_MESSAGE, 'zh')).toBe(zh['notice.openMode'])

    // Verify exact active-call refusal emitted by appStore.startCall.
    resetAppStore()
    useAppStore.getState().startCall('cham-a')
    expect(useAppStore.getState().startCall('cham-b')).toBe(false)
    const callNotice = useAppStore.getState().callNotice
    expect(callNotice).toBeTruthy()
    expect(translateKnownNotice(callNotice, 'zh')).toBe(zh['notice.callAlreadyActive'])

    // Voice & Web Push / native background ring details and dynamic patterns.
    expect(translateKnownNotice('Connecting to voice room…', 'zh')).toBe(zh['voice.connectingRoom'])
    expect(translateKnownNotice('Voice WebSocket connection failed (code 1006).', 'zh')).toBe(
      '语音 WebSocket 连接失败（错误码 1006）。',
    )
    expect(translateKnownNotice('Could not access microphone: NotFoundError', 'zh')).toBe(
      '无法访问麦克风：NotFoundError',
    )
    expect(
      translateKnownNotice('Monitoring up to 4 hubs; 2 additional hub(s) excluded.', 'zh'),
    ).toBe('最多同时监听 4 个中心；其余 2 个中心已跳过。')
    expect(
      translateKnownNotice('This browser does not support background Web Push notifications.', 'zh'),
    ).toBe(zh['push.unsupported'])
    expect(
      translateKnownNotice('Chamber was created but could not start: missing agent', 'zh'),
    ).toBe('休眠舱已创建，但启动失败：missing agent')

    // Voice tool progress, call duration/note warnings, hubClient errors, and hub refusals.
    expect(translateKnownNotice('Browsing project files…', 'zh')).toBe('正在浏览项目文件…')
    expect(translateKnownNotice('Reading example.ts…', 'zh')).toBe('正在读取 example.ts…')
    expect(translateKnownNotice('Searching "foo"…', 'zh')).toBe('正在搜索“foo”…')
    expect(
      translateKnownNotice('Searching "very long query exceeding limit\n... [truncated]"…', 'zh'),
    ).toBe('正在搜索“very long query exceeding limit\n... [truncated]”…')
    expect(translateKnownNotice('Searching web: "rydberg"…', 'zh')).toBe('正在联网搜索：“rydberg”…')
    expect(
      translateKnownNotice('Searching web: "very long web query exceeding limit\n... [truncated]"…', 'zh'),
    ).toBe('正在联网搜索：“very long web query exceeding limit\n... [truncated]”…')
    expect(translateKnownNotice('Running custom_tool…', 'zh')).toBe('正在运行 custom_tool…')
    expect(translateKnownNotice('1 minute remaining on this call.', 'zh')).toBe('本次通话还剩 1 分钟。')
    expect(translateKnownNotice('Call duration limit reached; wrapping up.', 'zh')).toBe(
      '已达单次通话时长上限，正在结束通话。',
    )
    expect(translateKnownNotice('Note limit reached for this call.', 'zh')).toBe(
      '本次通话的便笺数量已达上限。',
    )
    expect(
      translateKnownNotice('Chamber was created but the hub did not report its id', 'zh'),
    ).toBe('休眠舱已创建，但中心未返回其 ID')
    expect(translateKnownNotice('Stop the chamber before archiving it', 'zh')).toBe(
      '请先停止该休眠舱，再归档它。',
    )
    expect(translateKnownNotice('Invalid native credential record', 'zh')).toBe(
      zh['native.invalidCredentialRecord'],
    )
    expect(
      translateKnownNotice(
        'Native credential verification failed; previous hub settings were preserved',
        'zh',
      ),
    ).toBe(zh['native.credentialVerifyFailed'])
    expect(
      translateKnownNotice(
        'A saved hub token is unavailable in device storage. Restore credential access before continuing.',
        'zh',
      ),
    ).toBe(zh['native.savedTokenUnavailable'])
  })

  test('useI18n does not re-render when preference changes without changing resolved locale', () => {
    let renders = 0
    function Probe() {
      const { t: tr } = useI18n()
      renders += 1
      return <span>{tr('common.save')}</span>
    }

    applyLanguage('')
    expect(getLocale()).toBe('en')
    render(<Probe />)
    expect(renders).toBe(1)

    act(() => {
      applyLanguage('en')
    })
    expect(renders).toBe(1)

    act(() => {
      applyLanguage('zh')
    })
    expect(renders).toBe(2)
  })
})

describe('localized date/time formatting', () => {
  const now = new Date(2026, 7, 15, 14, 30, 0) // 2026-08-15 14:30 local

  test('formats separators, list timestamps, relative times, and image previews in zh', () => {
    const todayTs = Math.floor(new Date(2026, 7, 15, 9, 5, 0).getTime() / 1000)
    const yestTs = Math.floor(new Date(2026, 7, 14, 19, 32, 0).getTime() / 1000)
    const olderTs = Math.floor(new Date(2025, 4, 3, 8, 15, 0).getTime() / 1000)

    expect(separatorLabel(todayTs, now, undefined, 'zh')).toBe('今天 09:05')
    expect(separatorLabel(yestTs, now, undefined, 'zh')).toBe('昨天 19:32')
    expect(separatorLabel(olderTs, now, undefined, 'zh')).toBe('2025年5月3日 08:15')

    expect(listTimeLabel(yestTs, now, 'zh')).toBe('昨天')
    expect(relativeTimeLabel(new Date(now.getTime() - 5 * 60_000).toISOString(), now, 'zh')).toBe(
      '5 分钟前',
    )
    expect(previewText('![](a.png)', 'zh')).toBe('[图片]')
  })
})

describe('UI language switching', () => {
  test('SettingsSheet switches the UI live between English and Chinese', async () => {
    resetAppStore()
    useAppStore.setState({
      creds: { token: 't', name: 'Alice', role: 'owner' },
      hubRole: 'owner',
      settingsOpen: true,
    })

    render(<SettingsSheet />)
    expect(screen.getByRole('dialog', { name: 'Settings' })).toBeInTheDocument()

    await userEvent.click(screen.getByRole('radio', { name: '中文' }))
    expect(screen.getByRole('dialog', { name: '设置' })).toBeInTheDocument()
    expect(screen.getByText('外观')).toBeInTheDocument()
    expect(screen.getByText('语言')).toBeInTheDocument()
    expect(document.documentElement.lang).toBe('zh-CN')

    await userEvent.click(screen.getByRole('radio', { name: 'English' }))
    expect(screen.getByRole('dialog', { name: 'Settings' })).toBeInTheDocument()
    expect(document.documentElement.lang).toBe('en')
  })

  test('LoginView translates session notices and updates active form errors live on language switch', async () => {
    resetAppStore()
    const fetchSpy = vi
      .spyOn(globalThis, 'fetch')
      .mockResolvedValue(new Response(null, { status: 401 }))
    try {
      applyLanguage('en')
      render(<LoginView />)

      await userEvent.type(screen.getByLabelText('Access token'), 'bad-token')
      await userEvent.click(screen.getByRole('button', { name: 'Sign in' }))
      expect(await screen.findByRole('alert')).toHaveTextContent(en['login.tokenRejected'])

      // Switching language while the error is already shown re-translates it immediately.
      await userEvent.click(screen.getByRole('button', { name: '中文' }))
      expect(screen.getByRole('alert')).toHaveTextContent(zh['login.tokenRejected'])
      expect(screen.getByRole('button', { name: '登录' })).toBeInTheDocument()

      await userEvent.click(screen.getByRole('button', { name: 'English' }))
      expect(screen.getByRole('alert')).toHaveTextContent(en['login.tokenRejected'])
    } finally {
      fetchSpy.mockRestore()
    }
  })

  test('ChamberStatusSheet localizes hub lifecycle feedback and error verbs in zh and updates live', async () => {
    resetAppStore()
    const client = new HubClient({ token: 't' })
    vi.spyOn(client, 'chamberStatus').mockResolvedValue({
      running: false,
      agent_running: false,
      completed: false,
      completion_summary: null,
      task: '',
      session: 1,
      next_wake: null,
      agent: 'pi',
      config_agent: 'pi',
      has_config: true,
      project_dirs: [],
      settings_rows: [],
      plan_html: '',
      plan_content: '',
      notes_html: '',
      session_summary: null,
      daily_digests: [],
      log_tail: '',
      managed_by_hub: true,
    })
    vi.spyOn(client, 'chamberTodos').mockResolvedValue([])
    const lifecycleSpy = vi
      .spyOn(client, 'lifecycle')
      .mockResolvedValueOnce({ ok: true, message: 'Started' })
      .mockResolvedValueOnce({ ok: true, message: 'archived' })
      .mockRejectedValueOnce(new TypeError('network down'))
    useAppStore.setState({
      creds: { token: 't', name: 'Alice', role: 'owner' },
      hubRole: 'owner',
      client,
    })

    applyLanguage('zh')
    render(
      <ChamberStatusSheet
        chamber={{
          id: 'cham-a',
          name: 'alpha',
          running: false,
          agentRunning: false,
          nextWakeDisplay: null,
          completed: false,
          archived: false,
          hasOpenQuestion: false,
        }}
        isOwner
        onClose={() => {}}
      />,
    )

    await userEvent.click(await screen.findByRole('button', { name: '启动' }))
    expect(await screen.findByRole('status')).toHaveTextContent('已启动')

    // Switching language updates the already-displayed toast live and preserves original EN casing.
    act(() => {
      applyLanguage('en')
    })
    expect(screen.getByRole('status')).toHaveTextContent('Started')

    await userEvent.click(screen.getByRole('button', { name: 'Archive' }))
    expect(await screen.findByRole('status')).toHaveTextContent('archived')
    act(() => {
      applyLanguage('zh')
    })
    expect(screen.getByRole('status')).toHaveTextContent('已归档')

    // Network failure localizes the action verb in zh instead of interpolating raw "start".
    await userEvent.click(screen.getByRole('button', { name: '启动' }))
    expect(await screen.findByRole('alert')).toHaveTextContent('无法启动 alpha，请检查网络后重试。')
    expect(lifecycleSpy).toHaveBeenCalledTimes(3)
  })

  test('ConversationView pending transcript request updates title and error live on language switch', async () => {
    resetAppStore()
    let rejectTranscript!: (err: Error) => void
    const client = new HubClient({ token: 't' })
    vi.spyOn(client, 'getMessagePage').mockResolvedValue({ messages: [], next: null })
    vi.spyOn(client, 'fetchTextFor').mockImplementation(
      () =>
        new Promise<string>((_resolve, reject) => {
          rejectTranscript = reject
        }),
    )
    useAppStore.setState({
      creds: { token: 't', name: 'Owner', role: 'owner' },
      selfName: 'Owner',
      hubRole: 'owner',
      hubAccess: 'owner',
      client,
      chambers: [
        {
          id: 'cham-a',
          name: 'alpha',
          running: true,
          agentRunning: false,
          nextWakeDisplay: null,
          completed: false,
          archived: false,
          hasOpenQuestion: false,
        },
      ],
      loadedChambers: ['cham-a'],
      messagesByChamber: {
        'cham-a': [
          {
            id: 'outbox/call-1.md',
            chamberId: 'cham-a',
            direction: 'outbox',
            sender: 'voice-call',
            subject: 'Voice call summary',
            body: 'Summary body',
            timestamp: '2026-12-13T12:00:00',
            session: null,
            isQuestion: false,
            kind: 'call_summary',
            callMeta: {
              call_id: 'call-1',
              caller: 'Friend',
              duration_secs: 60,
              transcript: 'calls/call-1.md',
            },
          },
        ],
      },
    })

    applyLanguage('en')
    render(<ConversationView chamberId="cham-a" />)

    await userEvent.click(screen.getByRole('button', { name: /Expand summary for Voice call with Friend/i }))
    await userEvent.click(screen.getByRole('button', { name: 'Transcript' }))
    expect(screen.getByRole('heading', { name: 'Call with Friend' })).toBeInTheDocument()

    // Switch language while the transcript request is still pending.
    act(() => {
      applyLanguage('zh')
    })
    expect(screen.getByRole('heading', { name: '与 Friend 的通话' })).toBeInTheDocument()
    expect(screen.getByText('正在加载逐字稿…')).toBeInTheDocument()

    // Failing after the switch must render the Chinese error, not a stale English closure.
    act(() => {
      rejectTranscript(new Error('network'))
    })
    expect(await screen.findByText('无法加载通话逐字稿，请检查网络后重试。')).toBeInTheDocument()
  })

  test('CallOverlay localizes tool activity and call warnings live without restarting the session', async () => {
    resetAppStore()
    let capturedCallbacks: ConstructorParameters<typeof VoiceSession>[0] | null = null
    const startSpy = vi.spyOn(VoiceSession.prototype, 'start').mockImplementation(async function (
      this: VoiceSession,
    ) {
      capturedCallbacks = (this as unknown as { cb: ConstructorParameters<typeof VoiceSession>[0] })
        .cb
      return new Promise<void>(() => {})
    })
    const disposeSpy = vi.spyOn(VoiceSession.prototype, 'dispose').mockImplementation(() => {})
    try {
      const client = new HubClient({ token: 't' })
      vi.spyOn(client, 'createVoiceTicket').mockResolvedValue({
        ticket: 't',
        ws_path: '/api/chambers/cham-a/voice?ticket=t',
        expires_in: 30,
        access: 'owner',
        can_act: true,
        max_secs: 600,
      })
      useAppStore.setState({
        creds: { token: 't', name: 'Owner', role: 'owner' },
        hubRole: 'owner',
        hubAccess: 'owner',
        voiceEnabled: true,
        client,
        chambers: [
          {
            id: 'cham-a',
            name: 'alpha',
            running: true,
            agentRunning: false,
            nextWakeDisplay: null,
            completed: false,
            archived: false,
            hasOpenQuestion: false,
          },
        ],
      })
      useAppStore.getState().startCall('cham-a')
      applyLanguage('zh')
      render(<CallOverlay chamberId="cham-a" />)

      await waitFor(() => expect(capturedCallbacks).not.toBeNull())
      act(() => {
        capturedCallbacks!.onPhase('thinking', 'Reading example.ts…')
        capturedCallbacks!.onWarning('1 minute remaining on this call.')
      })

      expect(screen.getByText('正在读取 example.ts…')).toBeInTheDocument()
      expect(screen.getByText('本次通话还剩 1 分钟。')).toBeInTheDocument()

      // Truncated multiline search queries from hub truncate_chars localize cleanly too.
      act(() => {
        capturedCallbacks!.onPhase(
          'thinking',
          'Searching web: "multiline truncated query\n... [truncated]"…',
        )
      })
      expect(
        screen.getByText(/正在联网搜索：“multiline truncated query/),
      ).toBeInTheDocument()

      // Live switch back to English updates both detail and warning without restarting VoiceSession.
      act(() => {
        applyLanguage('en')
      })
      expect(screen.getByText(/Searching web: "multiline truncated query/)).toBeInTheDocument()
      expect(screen.getByText('1 minute remaining on this call.')).toBeInTheDocument()
      expect(startSpy).toHaveBeenCalledTimes(1)
    } finally {
      startSpy.mockRestore()
      disposeSpy.mockRestore()
    }
  })

  test('SettingsSheet translates native Android notification warnings and updates live', async () => {
    resetAppStore()
    const originalUa = navigator.userAgent
    const invoke = vi.fn(async (cmd: string) => {
      if (cmd === 'configure_background_monitor') {
        return {
          supported: true,
          active: false,
          configuredHubs: 0,
          excludedHubs: [],
          fgsRunning: false,
          notificationsEnabled: false,
          callChannelEnabled: true,
          fullScreenAllowed: true,
          warning: 'Notifications are disabled for Cryochamber in Android settings.',
        }
      }
      return {
        supported: true,
        active: false,
        configuredHubs: 0,
        excludedHubs: [],
        fgsRunning: false,
        notificationsEnabled: false,
        callChannelEnabled: true,
        fullScreenAllowed: true,
      }
    })
    ;(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ = {}
    ;(window as unknown as { __TAURI__?: unknown }).__TAURI__ = { core: { invoke } }
    Object.defineProperty(navigator, 'userAgent', {
      value: 'Mozilla/5.0 (Linux; Android 14) AppleWebKit/537.36',
      configurable: true,
    })
    try {
      const hub = makeHubAccount({
        url: 'https://hub.example',
        token: 'owner-tok',
        label: 'Lab',
        role: 'owner',
        trust: { kind: 'https' },
      })
      const hubClient = new HubClient({ token: hub.token, fetch: vi.fn() })
      vi.spyOn(hubClient, 'hostConfig').mockResolvedValue({ default_agent: 'pi' })
      useAppStore.getState().initApp([hub], new MemoryHubsBackend(), () => hubClient)
      useAppStore.setState({
        settingsOpen: true,
        roleByHub: { [hub.id]: 'owner' },
      })

      applyLanguage('zh')
      render(<SettingsSheet />)

      await userEvent.click(screen.getByRole('checkbox', { name: '后台来电响铃' }))
      expect(await screen.findByText(zh['settings.androidNotifDisabled'])).toBeInTheDocument()

      await userEvent.click(screen.getByRole('radio', { name: 'English' }))
      expect(screen.getByText(en['settings.androidNotifDisabled'])).toBeInTheDocument()
    } finally {
      delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__
      delete (window as unknown as { __TAURI__?: unknown }).__TAURI__
      Object.defineProperty(navigator, 'userAgent', { value: originalUa, configurable: true })
    }
  })

  test('MessageBody decorated code copy and attachment labels update cleanly on language switch', async () => {
    applyLanguage('en')
    const fetchBlob = vi.fn(async () => new Blob(['hello']))
    const source = [
      '```ts',
      'const x = 1',
      '```',
      '',
      '[report.txt](/api/chambers/c1/files/report.txt "attachment:42")',
    ].join('\n')

    const { container } = render(
      <MessageBody source={source} fetchBlob={fetchBlob} chamberId="c1" />,
    )

    await waitFor(() => {
      expect(container.querySelector('button.code-copy')?.textContent).toBe('Copy')
      expect(container.querySelector('button[data-file-preview]')?.textContent).toBe('Preview')
      expect(container.querySelector('.attachment-card a')?.getAttribute('title')).toBe('Download')
      expect(container.querySelector('.attachment-card small')?.textContent).toBe('42 B')
    })

    act(() => {
      applyLanguage('zh')
    })

    await waitFor(() => {
      expect(container.querySelector('button.code-copy')?.textContent).toBe('复制')
      expect(container.querySelector('button[data-file-preview]')?.textContent).toBe('预览')
      expect(container.querySelector('.attachment-card a')?.getAttribute('title')).toBe('下载')
    })
  })

  test('ProjectsView guest + sheet links to the Chinese setup docs when in zh', async () => {
    resetAppStore()
    useAppStore.setState({
      creds: { token: 't', name: 'Guest', role: 'invite' },
      hubRole: 'invite',
      chambersLoaded: true,
      chambers: [],
    })
    applyLanguage('zh')

    render(<ProjectsView />)
    await userEvent.click(screen.getByRole('button', { name: '新建休眠舱' }))
    const link = await screen.findByRole('link', { name: /搭建自己的 Cryohub/ })
    expect(link).toHaveAttribute(
      'href',
      'https://giggleliu.github.io/cryochamber/zh/guide/getting-started.html',
    )
    resetLanguage()
  })
})
