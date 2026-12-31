import { isAndroidTauri } from './env'
import { b64decode } from './pinnedFetch'
import { tauriInvoke } from './tauri'
import type { UiMessage } from './i18n'

export interface AndroidSharedFileMeta {
  fileId: string
  filename: string
  mime: string
  size: number
}

export interface AndroidSharedBatch {
  batchId: string
  source?: 'send' | 'view' | string
  text: string
  files: AndroidSharedFileMeta[]
  oversizedFiles: string[]
  failedFiles?: string[]
  truncatedCount: number
}

interface RawSharedFilePayload {
  filename: string
  mime: string
  data_b64: string
}

export interface MaterializedSharedBatch {
  text: string
  files: File[]
  notice: UiMessage | null
}

/** Peek all queued Android share-in batches without discarding them yet. */
export async function drainPendingAndroidShares(): Promise<AndroidSharedBatch[]> {
  if (!isAndroidTauri()) return []
  try {
    const raw = await tauriInvoke<AndroidSharedBatch[]>('drain_pending_shared_items')
    return Array.isArray(raw) ? raw : []
  } catch {
    return []
  }
}

/** Discard a queued Android share-in batch and delete its cached temp files. */
export async function discardAndroidShareBatch(batchId: string): Promise<void> {
  if (!isAndroidTauri() || !batchId) return
  try {
    await tauriInvoke<void>('discard_shared_batch', { batchId })
  } catch {
    /* best-effort cleanup */
  }
}

/** Build a single warning banner if any files in a share batch were skipped or unreadable. */
export function shareBatchWarning(batch: AndroidSharedBatch): UiMessage | null {
  if ((batch.failedFiles?.length ?? 0) > 0) {
    return {
      key: 'share.failedFilesSkipped',
      vars: { names: batch.failedFiles!.join(', ') },
    }
  }
  if (batch.oversizedFiles.length > 0) {
    return {
      key: 'share.oversizedSkipped',
      vars: { names: batch.oversizedFiles.join(', ') },
    }
  }
  if (batch.truncatedCount > 0) {
    return { key: 'share.truncatedSkipped' }
  }
  return null
}

/**
 * Pull each file in `batch` sequentially from the native temp cache, decode
 * into browser `File` objects for `<Composer>`, and always clean up the native
 * temp directory afterwards.
 */
export async function materializeAndroidShareBatch(
  batch: AndroidSharedBatch,
): Promise<MaterializedSharedBatch> {
  const files: File[] = []
  try {
    for (const meta of batch.files) {
      const payload = await tauriInvoke<RawSharedFilePayload>('take_shared_file', {
        batchId: batch.batchId,
        fileId: meta.fileId,
      })
      const bytes = b64decode(payload.data_b64)
      const mime = payload.mime || meta.mime || 'application/octet-stream'
      const filename = payload.filename || meta.filename || 'shared-file'
      files.push(new File([bytes], filename, { type: mime }))
    }
    return {
      text: batch.text.trim(),
      files,
      notice: shareBatchWarning(batch),
    }
  } finally {
    await discardAndroidShareBatch(batch.batchId)
  }
}
