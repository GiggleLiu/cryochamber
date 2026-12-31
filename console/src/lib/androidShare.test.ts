import { afterEach, beforeEach, describe, expect, test, vi } from 'vitest'
import type { Chamber } from '../api/types'
import {
  discardAndroidShareBatch,
  drainPendingAndroidShares,
  materializeAndroidShareBatch,
  shareBatchWarning,
  type AndroidSharedBatch,
} from './androidShare'
import {
  areShareDestinationsReady,
  selectWritableShareTargets,
} from '../hooks/useAndroidShareTarget'

const mockInvoke = vi.fn()
const mockIsAndroidTauri = vi.fn()

vi.mock('./tauri', () => ({
  tauriInvoke: (...args: unknown[]) => mockInvoke(...args),
}))

vi.mock('./env', () => ({
  isAndroidTauri: () => mockIsAndroidTauri(),
}))

function chamber(id: string, name: string, overrides: Partial<Chamber> = {}): Chamber {
  return {
    id,
    name,
    running: true,
    agentRunning: false,
    session: 1,
    nextWakeDisplay: null,
    hasOpenQuestion: false,
    hasMissedCall: false,
    completed: false,
    archived: false,
    ...overrides,
  }
}

beforeEach(() => {
  mockInvoke.mockReset()
  mockIsAndroidTauri.mockReturnValue(true)
})

afterEach(() => {
  vi.restoreAllMocks()
})

describe('androidShare', () => {
  test('drains pending batches only on Android Tauri', async () => {
    mockIsAndroidTauri.mockReturnValue(false)
    expect(await drainPendingAndroidShares()).toEqual([])
    expect(mockInvoke).not.toHaveBeenCalled()

    mockIsAndroidTauri.mockReturnValue(true)
    const batches: AndroidSharedBatch[] = [
      { batchId: 'b-1', text: 'hello', files: [], oversizedFiles: [], truncatedCount: 0 },
    ]
    mockInvoke.mockResolvedValueOnce(batches)
    expect(await drainPendingAndroidShares()).toEqual(batches)
    expect(mockInvoke).toHaveBeenCalledWith('drain_pending_shared_items')
  })

  test('materializes files sequentially from base64 and always discards the batch', async () => {
    const batch: AndroidSharedBatch = {
      batchId: 'batch-1',
      text: '  check these  ',
      files: [
        { fileId: 'f-1', filename: 'notes.txt', mime: 'text/plain', size: 5 },
        { fileId: 'f-2', filename: 'plot.png', mime: 'image/png', size: 3 },
      ],
      oversizedFiles: ['huge.mp4'],
      truncatedCount: 0,
    }
    mockInvoke
      .mockResolvedValueOnce({ filename: 'notes.txt', mime: 'text/plain', data_b64: btoa('hello') })
      .mockResolvedValueOnce({ filename: 'plot.png', mime: 'image/png', data_b64: btoa('PNG') })
      .mockResolvedValueOnce(undefined)

    const result = await materializeAndroidShareBatch(batch)
    expect(result.text).toBe('check these')
    expect(result.files).toHaveLength(2)
    expect(result.files[0].name).toBe('notes.txt')
    expect(result.files[0].type).toBe('text/plain')
    expect(result.files[0].size).toBe(5)
    expect(result.files[1].name).toBe('plot.png')
    expect(result.notice).toEqual({
      key: 'share.oversizedSkipped',
      vars: { names: 'huge.mp4' },
    })
    expect(mockInvoke).toHaveBeenNthCalledWith(1, 'take_shared_file', {
      batchId: 'batch-1',
      fileId: 'f-1',
    })
    expect(mockInvoke).toHaveBeenNthCalledWith(2, 'take_shared_file', {
      batchId: 'batch-1',
      fileId: 'f-2',
    })
    expect(mockInvoke).toHaveBeenNthCalledWith(3, 'discard_shared_batch', {
      batchId: 'batch-1',
    })
  })

  test('discards the native batch even when take_shared_file rejects', async () => {
    const batch: AndroidSharedBatch = {
      batchId: 'batch-err',
      text: '',
      files: [{ fileId: 'f-1', filename: 'a.pdf', mime: 'application/pdf', size: 10 }],
      oversizedFiles: [],
      truncatedCount: 0,
    }
    mockInvoke
      .mockRejectedValueOnce(new Error('missing file'))
      .mockResolvedValueOnce(undefined)

    await expect(materializeAndroidShareBatch(batch)).rejects.toThrow('missing file')
    expect(mockInvoke).toHaveBeenLastCalledWith('discard_shared_batch', {
      batchId: 'batch-err',
    })
  })

  test('shareBatchWarning reports failed files, oversized files, and truncation in priority order', () => {
    expect(
      shareBatchWarning({
        batchId: 'b',
        source: 'view',
        text: '',
        files: [],
        oversizedFiles: ['big.mp4'],
        failedFiles: ['secret.pdf'],
        truncatedCount: 3,
      }),
    ).toEqual({ key: 'share.failedFilesSkipped', vars: { names: 'secret.pdf' } })
    expect(
      shareBatchWarning({
        batchId: 'b',
        text: '',
        files: [],
        oversizedFiles: [],
        truncatedCount: 3,
      }),
    ).toEqual({ key: 'share.truncatedSkipped' })
    expect(
      shareBatchWarning({
        batchId: 'b',
        text: '',
        files: [],
        oversizedFiles: [],
        truncatedCount: 0,
      }),
    ).toBeNull()
  })

  test('areShareDestinationsReady waits until reachable hubs finish indexing and whoami', () => {
    expect(
      areShareDestinationsReady({
        mode: 'app',
        chambersLoaded: true,
        hubAccessPending: false,
        hubs: [{ id: 'h1' }, { id: 'h2' }],
        hubEpochByHub: { h1: 1 },
        accessPendingHubs: ['h2'],
        connectionByHub: { h1: 'live', h2: 'connecting' },
        authFailedHubs: [],
        pinFailedHubs: [],
      }),
    ).toBe(false)
    expect(
      areShareDestinationsReady({
        mode: 'app',
        chambersLoaded: true,
        hubAccessPending: false,
        hubs: [{ id: 'h1' }, { id: 'h2' }],
        hubEpochByHub: { h1: 1 },
        accessPendingHubs: ['h2'],
        connectionByHub: { h1: 'live', h2: 'offline' },
        authFailedHubs: [],
        pinFailedHubs: [],
      }),
    ).toBe(true)
  })

  test('discardAndroidShareBatch is a no-op off Android', async () => {
    mockIsAndroidTauri.mockReturnValue(false)
    await discardAndroidShareBatch('batch-1')
    expect(mockInvoke).not.toHaveBeenCalled()
  })
})

describe('selectWritableShareTargets', () => {
  test('filters out visitor rooms, prefers non-archived, and sorts active chamber first', () => {
    const h1 = '00000001'
    const h2 = '00000002'
    const h3 = '00000003'
    const targets = selectWritableShareTargets(
      [
        chamber(`${h1}:alpha`, 'alpha', { hubId: h1 }),
        chamber(`${h1}:old`, 'old', { hubId: h1, archived: true }),
        chamber(`${h2}:guest-vis`, 'guest-vis', { hubId: h2 }),
        chamber(`${h3}:collab`, 'collab', { hubId: h3 }),
      ],
      {
        mode: 'app',
        hubs: [
          { id: h1, url: 'https://h1.example' },
          { id: h2, url: 'https://h2.example' },
          { id: h3, url: 'https://h3.example' },
        ],
        roleByHub: { [h1]: 'owner', [h2]: 'invite', [h3]: 'invite' },
        accessByHub: { [h1]: 'owner', [h2]: 'visitor', [h3]: 'collaborator' },
        hubRole: null,
        hubAccess: null,
        hubAccessPending: false,
        accessPendingHubs: [],
        activeChamberId: `${h3}:collab`,
      },
    )
    expect(targets.map((c) => c.id)).toEqual([`${h3}:collab`, `${h1}:alpha`])
  })

  test('falls back to archived writable chambers only when all writable chambers are archived', () => {
    const targets = selectWritableShareTargets(
      [chamber('cham-old', 'old', { archived: true })],
      {
        mode: 'browser',
        hubs: [],
        roleByHub: {},
        accessByHub: {},
        hubRole: 'owner',
        hubAccess: 'owner',
        hubAccessPending: false,
        accessPendingHubs: [],
        activeChamberId: null,
      },
    )
    expect(targets.map((c) => c.id)).toEqual(['cham-old'])
  })
})
