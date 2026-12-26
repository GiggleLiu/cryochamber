import { FilePreview } from './FilePreview'
import { fileSize } from '../lib/attachments'
import { memo, useEffect, useLayoutEffect, useMemo, useRef, useState } from 'react'
import { sanitizeHtml } from './sanitize'
import { registerBackHandler } from '../lib/backStack'
import {
  chamberFileHref,
  filenameFromHref,
  triggerBlobDownload,
  CHAMBER_FILE_RE,
  HUB_FILES_RE,
} from '../lib/download'
import { IMAGE_EXT_RE, deferHubImages, inlineImageLinks } from '../lib/images'
import { isUnauthorized } from '../api/types'
import { renderUiMessage, t as tr, useI18n, type UiMessage } from '../lib/i18n'

export { sanitizeHtml } from './sanitize'
export { chamberFileUrl, filenameFromHref, isChamberRelativePath } from '../lib/download'

/** The markdown renderer pulls in markdown-it and KaTeX — a third of the
 * bundle. It is imported on first need and cached at module scope, so the whole
 * app shares one download and one instance. */
type MarkdownModule = typeof import('../lib/markdown')
let markdownModule: MarkdownModule | null = null
let markdownPending: Promise<MarkdownModule> | null = null

function loadMarkdown(): Promise<MarkdownModule> {
  markdownPending ??= import('../lib/markdown')
    .then((mod) => {
      markdownModule = mod
      return mod
    })
    .catch((err: unknown) => {
      // A chunk that 404s (typically: a new build deployed under this page)
      // must not poison every later message. Forget the attempt so the next
      // mount tries again; the caller keeps showing the plain-text fallback.
      markdownPending = null
      throw err
    })
  return markdownPending
}

/** Eagerly warm the markdown/KaTeX chunk during browser idle time so opening a
 * conversation does not first paint plain-text fallbacks and then re-parse all
 * 100 visible messages synchronously when the chunk lands. */
export function preloadMarkdown(): void {
  if (markdownModule || markdownPending) return
  void loadMarkdown().catch(() => {})
}

/** Bounded LRU cache of already-sanitized, image-normalized HTML strings.
 * Switching back and forth between rooms unmounts `ConversationView`; caching
 * final sanitized output makes re-entering a room instantaneous without
 * bypassing `sanitizeHtml` (every unique string still passes through it once). */
const MAX_RENDER_CACHE = 500
const renderCache = new Map<string, string>()

function getCachedHtml(key: string): string | undefined {
  const hit = renderCache.get(key)
  if (hit === undefined) return undefined
  renderCache.delete(key)
  renderCache.set(key, hit)
  return hit
}

function setCachedHtml(key: string, value: string): void {
  if (renderCache.has(key)) {
    renderCache.delete(key)
  } else if (renderCache.size >= MAX_RENDER_CACHE) {
    const oldest = renderCache.keys().next().value
    if (oldest !== undefined) renderCache.delete(oldest)
  }
  renderCache.set(key, value)
}

/** Only bubbles containing `<pre>`, `<a>`, or `<img>` need DOM decoration
 * (code copy buttons, file cards, or authenticated image blob swaps). Skipping
 * `MutationObserver` on plain prose avoids keeping ~100 live observers active
 * in every open conversation. */
const NEEDS_DECORATION_RE = /<(?:pre|table|a|img)\b/i
const PREVIEWABLE_EXT_RE = /\.(pdf|txt|md|csv|json|log|py|rs|ts|tsx|js|css|toml|yaml|yml)$/i

/** What a markdown message shows for the moment before the renderer arrives:
 * its own source, escaped. Never parsed — this is untrusted text. */
export function plainTextFallback(source: string): string {
  const escaped = source.replace(
    /[&<>"']/g,
    (c) =>
      ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c] as string,
  )
  return `<p>${escaped}</p>`
}

export const MessageBody = memo(function MessageBody({
  source,
  fetchBlob,
  chamberId,
}: {
  /** Raw markdown, rendered and then sanitized below. */
  source: string
  /** Authenticated fetcher for chamber attachments (the signed-in client's).
   * Absent for a bubble with no session behind it — a pending send. */
  fetchBlob?: (url: string) => Promise<Blob>
  /** Hub id of the chamber the message belongs to; chamber-relative links
   * (e.g. `articles/review.pdf`) resolve against it. Absent (older call
   * sites), relative links keep their default navigation. */
  chamberId?: string
}) {
  const { locale, t } = useI18n()
  const ref = useRef<HTMLDivElement>(null)
  // Upload path -> live object URL. Cached so innerHTML replacements and the
  // lightbox never refetch; revoked only on unmount.
  const blobCache = useRef(new Map<string, string>())
  // Whether the component is still mounted: a swap that resolves after unmount
  // must revoke the object URL it just made instead of caching it.
  const mounted = useRef(true)
  const [lightbox, setLightbox] = useState<{ src: string; alt: string } | null>(null)
  const lightboxRef = useRef<HTMLDialogElement>(null)
  const lightboxRestoreRef = useRef<HTMLElement | null>(null)
  // One inline alert slot for anything the body itself could not do: an
  // attachment that would not load, a clipboard that refused.
  const [notice, setNotice] = useState<UiMessage | { loadImageAlt: string } | null>(null)
  const [filePreview, setFilePreview] = useState<{ href: string; name: string } | null>(null)
  // Re-render once the lazily-imported renderer lands.
  const [, setMarkdownLoaded] = useState(markdownModule !== null)

  useEffect(() => {
    if (markdownModule) {
      setMarkdownLoaded(true)
      return
    }
    let alive = true
    loadMarkdown()
      .then(() => {
        if (alive) setMarkdownLoaded(true)
      })
      .catch(() => {
        // Stay on the fallback; a later mount retries.
      })
    return () => {
      alive = false
    }
  }, [])

  // Messages arrive as raw markdown; render first, then sanitize — the
  // sanitizer stays the single choke point for HTML entering the DOM.
  // Memoized so unrelated parent re-renders (e.g. thread activity polling)
  // neither re-run markdown/KaTeX nor hand React 19 a new `{ __html }` object
  // (React 19 diffs `dangerouslySetInnerHTML` by reference and rewrites
  // `innerHTML` on every fresh object literal, detaching live DOM nodes).
  const renderer = markdownModule
  const hasFetcher = Boolean(fetchBlob)
  const sanitized = useMemo(() => {
    const origin = typeof window !== 'undefined' ? window.location.origin : ''
    const cacheKey = `${renderer ? 'm' : 'p'}\0${hasFetcher ? '1' : '0'}\0${origin}\0${chamberId ?? ''}\0${source}`
    const cached = getCachedHtml(cacheKey)
    if (cached !== undefined) return cached

    const rendered = renderer
      ? renderer.renderMarkdown(source)
      : plainTextFallback(source)
    // A plain link to an image attachment becomes an inline thumbnail; this runs
    // after the sanitizer so nothing it inserts can widen what the sanitizer let
    // through. With a fetcher in hand, hub images then lose their `src` before
    // they reach the DOM: the browser must not request them unauthenticated
    // (a 401 and a broken-image glyph until the swap below lands).
    const inlined = inlineImageLinks(sanitizeHtml(rendered), chamberId)
    const out = hasFetcher ? deferHubImages(inlined, chamberId) : inlined
    setCachedHtml(cacheKey, out)
    return out
  }, [source, chamberId, hasFetcher, renderer])

  const html = useMemo(() => ({ __html: sanitized }), [sanitized])
  const needsDecoration = useMemo(() => NEEDS_DECORATION_RE.test(sanitized), [sanitized])

  // Authenticated image loading. React re-sets this div's innerHTML whenever
  // the rendered HTML changes (and dev StrictMode/remounts can do it too);
  // fresh DOM has plain upload srcs again, so a MutationObserver re-runs the
  // swap. NOTE: never attach per-node listeners inside this subtree — they are
  // silently orphaned by innerHTML replacement (that bug shipped once; clicks
  // are handled by delegation on the container below).
  useEffect(() => {
    if (!needsDecoration) return
    const root = ref.current
    if (!root) return
    const decorate = () => {
      // Unified code block card: header bar on top (language badge left, Copy
      // button right) over a seamless scrollable <pre>. Idempotent via a data
      // flag, since the observer re-runs after innerHTML replacements.
      for (const pre of Array.from(root.querySelectorAll('pre'))) {
        if (pre.dataset.copyWired === '1') {
          const btn = pre.closest('.code-block')?.querySelector<HTMLButtonElement>('button.code-copy')
          if (btn) {
            const label = btn.dataset.copied === '1' ? t('common.copied') : t('common.copy')
            if (btn.textContent !== label) btn.textContent = label
          }
          continue
        }
        pre.dataset.copyWired = '1'
        const wrap = document.createElement('div')
        wrap.className = 'code-block'
        pre.parentNode?.insertBefore(wrap, pre)
        const header = document.createElement('div')
        header.className = 'code-header'
        const language = pre.querySelector('code')?.className.match(/(?:^|\s)language-([\w+-]+)/)?.[1]
        const label = document.createElement('span')
        label.className = 'code-language'
        label.textContent = language ? language.slice(0, 32).toLowerCase() : ''
        header.appendChild(label)
        const btn = document.createElement('button')
        btn.className = 'code-copy'
        btn.type = 'button'
        btn.textContent = t('common.copy')
        header.appendChild(btn)
        wrap.appendChild(header)
        wrap.appendChild(pre)
      }
      // Wrap tables in a rounded horizontal scroller so wide comparison matrices
      // scroll cleanly without collapsing native table column layout.
      for (const table of Array.from(root.querySelectorAll('table'))) {
        if (table.dataset.tableWrapped === '1' || table.parentElement?.classList.contains('table-wrap')) {
          table.dataset.tableWrapped = '1'
          continue
        }
        table.dataset.tableWrapped = '1'
        const wrap = document.createElement('div')
        wrap.className = 'table-wrap'
        table.parentNode?.insertBefore(wrap, table)
        wrap.appendChild(table)
      }
      // Compact inline file chip: clicking the filename downloads, optional
      // size shows only when known, and previewable files get an inline Preview button.
      for (const link of Array.from(root.querySelectorAll<HTMLAnchorElement>('a'))) {
        const href = link.getAttribute('href') ?? ''
        const isHubFile = HUB_FILES_RE.test(href)
        const localUrl = isHubFile ? null : chamberFileHref(href, chamberId)
        const resolvedHref = isHubFile ? href : localUrl
        const hrefFileName = filenameFromHref(href)
        if (!resolvedHref || link.querySelector('img') || IMAGE_EXT_RE.test(hrefFileName)) continue
        const labelText = link.textContent?.trim() || ''
        const previewName = PREVIEWABLE_EXT_RE.test(labelText) ? labelText : hrefFileName
        const bytes =
          link.dataset.attachmentBytes ??
          (/^attachment:(\d+)$/.exec(link.getAttribute('title') ?? '')?.[1] ?? '')
        if (bytes) link.dataset.attachmentBytes = bytes
        const downloadLabel = t('messageBody.download')
        if (link.getAttribute('title') !== downloadLabel) {
          link.setAttribute('title', downloadLabel)
        }
        if (link.dataset.fileWired === '1') {
          const card = link.parentElement
          const preview = card?.querySelector<HTMLButtonElement>('button[data-file-preview]')
          if (preview) {
            const pText = t('messageBody.preview')
            const pAria = t('preview.label', { name: previewName })
            if (preview.textContent !== pText) preview.textContent = pText
            if (preview.getAttribute('aria-label') !== pAria) preview.setAttribute('aria-label', pAria)
            if (preview.dataset.filePreview !== resolvedHref) preview.dataset.filePreview = resolvedHref
            if (preview.dataset.fileName !== previewName) preview.dataset.fileName = previewName
          }
          continue
        }
        link.dataset.fileWired = '1'
        const wrap = document.createElement('span')
        wrap.className = 'attachment-card'
        link.parentNode?.insertBefore(wrap, link)
        wrap.appendChild(link)
        link.classList.add('attachment-name')
        if (bytes) {
          const size = document.createElement('small')
          size.textContent = fileSize(Number(bytes))
          wrap.appendChild(size)
        }
        if (fetchBlob && PREVIEWABLE_EXT_RE.test(previewName)) {
          const preview = document.createElement('button')
          preview.type = 'button'
          preview.className = 'attachment-preview-btn'
          preview.textContent = t('messageBody.preview')
          preview.setAttribute('aria-label', t('preview.label', { name: previewName }))
          preview.dataset.filePreview = resolvedHref
          preview.dataset.fileName = previewName
          wrap.appendChild(preview)
        }
      }
      // Authenticated images. Only this half needs the fetcher, so the
      // observer itself must not be gated on it.
      if (!fetchBlob) return
      for (const img of Array.from(root.querySelectorAll('img'))) {
        // Deferred by `deferHubImages` (the usual case) or still carrying a
        // plain hub src (HTML that reached the DOM some other way).
        const src = img.dataset.uploadSrc ?? img.getAttribute('src') ?? ''
        if (!HUB_FILES_RE.test(src) && !CHAMBER_FILE_RE.test(src)) continue
        const cached = blobCache.current.get(src)
        if (cached) {
          img.dataset.uploadSrc = src
          img.setAttribute('src', cached)
          img.dataset.authSwap = 'done'
          continue
        }
        if (img.dataset.authSwap === 'pending') continue
        img.dataset.authSwap = 'pending'
        img.dataset.uploadSrc = src
        // The result lands whatever happens to this effect in the meantime,
        // on every <img> that currently wants this file — not only the node
        // the fetch was started for. It used to be dropped once the effect
        // had been cleaned up, and that raced: React re-sets innerHTML on a
        // re-render, this effect's observer fires on that change *before*
        // the effect is cleaned up and marks the fresh node pending with a
        // closure about to be disposed, and the next effect then skips the
        // node as already claimed. The thumbnail stayed blank until the
        // lightbox fetched the file itself on tap.
        fetchBlob(src)
          .then((blob) => {
            const url = URL.createObjectURL(blob)
            if (!mounted.current) {
              if (typeof URL.revokeObjectURL === 'function') URL.revokeObjectURL(url)
              return
            }
            blobCache.current.set(src, url)
            const wanting = new Set<HTMLImageElement>([img])
            for (const el of Array.from(ref.current?.querySelectorAll('img') ?? [])) {
              if (el.dataset.uploadSrc === src) wanting.add(el)
            }
            for (const el of wanting) {
              el.setAttribute('src', url)
              el.dataset.authSwap = 'done'
            }
          })
          .catch(() => {
            delete img.dataset.authSwap
          })
      }
    }
    decorate()
    const observer = new MutationObserver(decorate)
    observer.observe(root, { childList: true, subtree: true })
    return () => observer.disconnect()
  }, [fetchBlob, sanitized, needsDecoration, locale, t, chamberId])

  // Revoke cached object URLs only when the component goes away for good.
  useEffect(() => {
    const cache = blobCache.current
    mounted.current = true
    return () => {
      mounted.current = false
      if (typeof URL.revokeObjectURL === 'function') {
        for (const url of cache.values()) URL.revokeObjectURL(url)
      }
      cache.clear()
    }
  }, [])

  // A modal must take focus when it opens and return it when it closes, or a
  // keyboard user lands at an arbitrary point in the message thread. Mounting
  // on a native `<dialog>` puts the lightbox in the browser top-layer above any
  // open Sheet or CallOverlay and keeps Escape from dismissing the parent Sheet.
  useLayoutEffect(() => {
    if (!lightbox) return
    const dialog = lightboxRef.current
    if (dialog && typeof dialog.showModal === 'function' && !dialog.open) {
      dialog.showModal()
    }
    dialog?.focus()
    const onKey = (e: KeyboardEvent) => {
      if (e.key !== 'Escape') return
      e.preventDefault()
      e.stopPropagation()
      setLightbox(null)
    }
    const unregisterBack = registerBackHandler(() => {
      setLightbox(null)
      return true
    })
    document.addEventListener('keydown', onKey, true)
    return () => {
      unregisterBack()
      document.removeEventListener('keydown', onKey, true)
      if (dialog?.open && typeof dialog.close === 'function') dialog.close()
      const restoreTo = lightboxRestoreRef.current
      lightboxRestoreRef.current = null
      if (restoreTo && document.contains(restoreTo)) restoreTo.focus()
    }
  }, [lightbox])

  function showLightbox(next: { src: string; alt: string }) {
    const active = document.activeElement
    lightboxRestoreRef.current = active instanceof HTMLElement ? active : null
    setLightbox(next)
  }

  function openLightbox(href: string, alt: string, innerImg: HTMLImageElement | null) {
    const cached = blobCache.current.get(href)
    if (cached) {
      showLightbox({ src: cached, alt })
      return
    }
    if (innerImg?.dataset.authSwap === 'done') {
      showLightbox({ src: innerImg.getAttribute('src') ?? href, alt })
      return
    }
    if (!fetchBlob) {
      showLightbox({ src: href, alt })
      return
    }
    fetchBlob(href)
      .then((blob) => {
        const url = URL.createObjectURL(blob)
        blobCache.current.set(href, url)
        showLightbox({ src: url, alt })
      })
      .catch((e) => {
        // A 401 here is not a broken image, it is a revoked session.
        if (isUnauthorized(e)) return
        setNotice({ loadImageAlt: alt })
      })
  }

  async function download(href: string, name: string) {
    if (!fetchBlob) return
    try {
      const blob = await fetchBlob(href)
      await triggerBlobDownload(blob, name)
      setNotice(null)
    } catch (e) {
      if (isUnauthorized(e)) return
      // A plain navigation would just hit the server without auth — surface
      // the failure instead of silently doing nothing.
      setNotice({ key: 'app.downloadFailed', vars: { name } })
    }
  }

  function closeFilePreview() {
    const href = filePreview?.href
    setFilePreview(null)
    // Rendering the message replaces its decorated buttons. Restore focus to
    // the current opener after that render, rather than the detached old node.
    requestAnimationFrame(() => {
      const buttons = ref.current?.querySelectorAll<HTMLButtonElement>('button[data-file-preview]')
      Array.from(buttons ?? []).find(button => button.dataset.filePreview === href)?.focus()
    })
  }

  /** The clipboard can refuse (permission, insecure context) or not exist at
   * all, so "Copied" is only honest once the write has actually resolved. */
  async function copyToClipboard(text: string): Promise<boolean> {
    try {
      if (!navigator.clipboard) return false
      await navigator.clipboard.writeText(text)
      return true
    } catch {
      return false
    }
  }

  // Delegated click handling: lives on the React-rendered container, so it
  // survives every innerHTML replacement of the message content.
  function onClick(e: React.MouseEvent) {
    const root = ref.current
    const target = e.target as Element
    // First branch: the copy button lives inside <pre>, sometimes inside an
    // anchor's ancestry, so it has to win before the attachment handlers.
    const preview = target.closest<HTMLElement>('button[data-file-preview]')
    if (preview && root?.contains(preview)) {
      e.preventDefault()
      setFilePreview({ href: preview.dataset.filePreview!, name: preview.dataset.fileName! })
      return
    }
    const copyBtn = target.closest('button.code-copy')
    if (copyBtn && root?.contains(copyBtn)) {
      e.preventDefault()
      const pre = copyBtn.closest('.code-block')?.querySelector('pre')
      const code = pre?.querySelector('code') ?? pre
      void copyToClipboard(code?.textContent ?? '').then((ok) => {
        if (!ok) {
          // The label stays "Copy" — claiming otherwise would send the user off
          // to paste something that is not on their clipboard.
          setNotice({ key: 'messageBody.copyFailed' })
          return
        }
        setNotice(null)
        const btnEl = copyBtn as HTMLElement
        btnEl.dataset.copied = '1'
        copyBtn.textContent = tr('common.copied')
        setTimeout(() => {
          delete btnEl.dataset.copied
          copyBtn.textContent = tr('common.copy')
        }, 1500)
      })
      return
    }
    const anchor = target.closest('a')
    if (anchor && root?.contains(anchor)) {
      const href = anchor.getAttribute('href') ?? ''
      // Chamber attachments: authenticated download / lightbox.
      if (HUB_FILES_RE.test(href)) {
        e.preventDefault()
        const name = filenameFromHref(href)
        const innerImg = anchor.querySelector('img')
        if (innerImg || IMAGE_EXT_RE.test(name)) {
          openLightbox(href, name, innerImg)
        } else {
          void download(href, name)
        }
        return
      }
      // Chamber-relative link (a file the agent produced on disk, e.g.
      // articles/review.pdf): same authenticated path, resolved against this
      // chamber. A plain navigation would 404 on the SPA route.
      const localUrl = chamberFileHref(href, chamberId)
      if (localUrl) {
        e.preventDefault()
        const name = filenameFromHref(href)
        const innerImg = anchor.querySelector('img')
        if (innerImg || IMAGE_EXT_RE.test(name)) {
          openLightbox(localUrl, name, innerImg)
        } else {
          void download(localUrl, name)
        }
        return
      }
      return // external link: default new tab
    }
    const img = target.closest('img')
    if (img && root?.contains(img)) {
      const alt = img.getAttribute('alt') ?? ''
      // A hub image goes through the authenticated path, cached or not — its
      // `src` may still be empty while the swap is in flight.
      const upload = img.dataset.uploadSrc
      if (upload) openLightbox(upload, alt, img)
      else showLightbox({ src: img.getAttribute('src') ?? '', alt })
    }
  }

  return (
    <>
      <div
        className="message-body"
        ref={ref}
        onClick={onClick}
        dangerouslySetInnerHTML={html}
      />
      {filePreview && fetchBlob && <FilePreview {...filePreview} fetchBlob={fetchBlob} onClose={closeFilePreview} />}
      {notice && (
        <p className="body-alert" role="alert">
          {'loadImageAlt' in notice
            ? t('messageBody.loadImageFailed', { name: notice.loadImageAlt || t('common.image') })
            : renderUiMessage(notice, locale)}
        </p>
      )}
      {lightbox && (
        <dialog
          className="lightbox"
          ref={lightboxRef}
          role="dialog"
          aria-modal="true"
          aria-label={lightbox.alt || t('common.image')}
          tabIndex={-1}
          onCancel={(e) => {
            e.preventDefault()
            e.stopPropagation()
            setLightbox(null)
          }}
          onClick={() => setLightbox(null)}
        >
          <img src={lightbox.src} alt={lightbox.alt} />
        </dialog>
      )}
    </>
  )
})
