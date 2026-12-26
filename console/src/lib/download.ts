/** Shared attachment helpers. Fetching is the client's job (it owns the token
 * and the 401 hook); what stays here is everything about the href and the save. */
import { isAndroidTauri, isTauri } from './env'
import { b64encode } from './pinnedFetch'
import { tauriInvoke } from './tauri'

const MAX_NATIVE_PDF_BYTES = 50 * 1024 * 1024

/** Chamber attachment routes: /api/chambers/{id}/files/{name}. They need the
 * Authorization header, so a plain navigation would 401. */
export const HUB_FILES_RE = /^\/api\/chambers\/[^/]+\/files\//

/** Chamber-file route: /api/chambers/{id}/file?path=… — chamber-local
 * research artifacts (articles/, .knowledge/) served with the same auth. */
export const CHAMBER_FILE_RE = /^\/api\/chambers\/[^/]+\/file\?path=/

/** A chamber-relative link the agent put in a message (e.g.
 * `articles/review.pdf`) — a file it produced on disk, served through the
 * authenticated chamber-file route below. Anything with a scheme, or rooted
 * at `/`, `#` or `?`, is not ours to resolve: it is external or SPA-local. */
export function isChamberRelativePath(href: string): boolean {
  if (HUB_FILES_RE.test(href)) return false
  if (/^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(href)) return false // scheme
  if (href.startsWith('/') || href.startsWith('#') || href.startsWith('?')) return false
  return href.length > 0
}

/** Authenticated URL for a chamber-local file at a chamber-relative path.
 *
 * The href may already carry percent-escapes (a space rendered as `%20`), so
 * it is decoded once — guarded, a bare `%` is left alone — and then each path
 * segment is re-encoded. The hub's `Query` extractor decodes once more, so
 * the on-disk name round-trips exactly: `my%20file.pdf` → `my file.pdf`. */
export function chamberFileUrl(chamberId: string, relPath: string): string {
  const pathPart = relPath.split(/[?#]/)[0]
  let decoded: string
  try {
    decoded = decodeURIComponent(pathPart)
  } catch {
    decoded = pathPart
  }
  return `/api/chambers/${chamberId}/file?path=${encodeURIComponent(decoded)}`
}

/** The authenticated URL for `href` when it is a chamber-relative path, or
 * null when it is not (external, absolute, or no chamber id known). */
export function chamberFileHref(href: string, chamberId?: string): string | null {
  if (!chamberId) return null
  if (!isChamberRelativePath(href)) return null
  return chamberFileUrl(chamberId, href)
}

/** Last path segment of an attachment href (query/fragment stripped), URL-decoded. */
export function filenameFromHref(href: string): string {
  const path = href.split(/[?#]/)[0]
  const last = path.split('/').filter(Boolean).pop() ?? ''
  try {
    return decodeURIComponent(last)
  } catch {
    return last
  }
}

async function blobToUint8Array(blob: Blob): Promise<Uint8Array> {
  if (typeof blob.arrayBuffer === 'function') {
    return new Uint8Array(await blob.arrayBuffer())
  }
  const buffer = await new Promise<ArrayBuffer>((resolve, reject) => {
    const reader = new FileReader()
    reader.onload = () => resolve(reader.result as ArrayBuffer)
    reader.onerror = () => reject(reader.error ?? new Error('Could not read file'))
    reader.readAsArrayBuffer(blob)
  })
  return new Uint8Array(buffer)
}

/** Save a blob under `name`. On Android Tauri, WebView drops `blob:` anchor
 * downloads, so bytes go through the native `FileProvider` share/save bridge.
 * Everywhere else uses a temporary anchor whose object URL is revoked lazily
 * (Safari aborts the save if revoked synchronously). */
export async function triggerBlobDownload(blob: Blob, name: string): Promise<void> {
  if (isAndroidTauri()) {
    const bytes = await blobToUint8Array(blob)
    await tauriInvoke('save_or_share_file', {
      filename: name,
      mime: blob.type || 'application/octet-stream',
      dataB64: b64encode(bytes),
    })
    return
  }
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = name
  document.body.appendChild(link)
  link.click()
  link.remove()
  setTimeout(() => URL.revokeObjectURL(url), 60_000)
}

/** Open a verified PDF blob in the OS PDF viewer via the native Tauri shell. */
export async function openNativePdf(blob: Blob, name: string): Promise<void> {
  if (!isTauri()) {
    throw new Error('Native PDF viewer is only available in the app.')
  }
  if (blob.size > MAX_NATIVE_PDF_BYTES) {
    throw new Error('File exceeds the 50 MiB download limit.')
  }
  const bytes = await blobToUint8Array(blob)
  await tauriInvoke('open_pdf_file', {
    filename: name,
    dataB64: b64encode(bytes),
  })
}

/** Fetch with the given authenticated fetcher and save under the href's name. */
export async function downloadUpload(
  fetchBlob: (url: string) => Promise<Blob>,
  url: string,
): Promise<void> {
  const blob = await fetchBlob(url)
  await triggerBlobDownload(blob, filenameFromHref(url))
}
