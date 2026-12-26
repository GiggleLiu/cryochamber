import { useEffect, useRef, useState } from 'react'
import { Sheet } from './Sheet'
import { openNativePdf, triggerBlobDownload } from '../lib/download'
import { isTauri } from '../lib/env'
import { useI18n, type MessageKey } from '../lib/i18n'

export function FilePreview({ href, name, fetchBlob, onClose }: {
  href: string; name: string; fetchBlob: (url: string) => Promise<Blob>; onClose: () => void
}) {
  const { t } = useI18n()
  const onCloseRef = useRef(onClose)
  onCloseRef.current = onClose
  const activeRef = useRef(true)
  const [file, setFile] = useState<{ blob: Blob; url?: string; text?: string; truncated?: boolean } | null>(null)
  const [errorKey, setErrorKey] = useState<MessageKey | null>(null)
  const [openingNative, setOpeningNative] = useState(false)
  const [verifiedNativePdf, setVerifiedNativePdf] = useState(false)
  const isPdf = /\.pdf$/i.test(name)
  const useNativePdf = isPdf && isTauri()

  useEffect(() => {
    let active = true
    activeRef.current = true
    let url: string | undefined
    setFile(null)
    setErrorKey(null)
    setOpeningNative(false)
    setVerifiedNativePdf(false)
    void fetchBlob(href).then(async blob => {
      if (!active) return
      if (isPdf) {
        const header = await blob.slice(0, 5).text()
        if (!active) return
        if (header !== '%PDF-') {
          setFile({ blob })
          setErrorKey('preview.pdfUnavailable')
          return
        }
        if (useNativePdf) {
          setFile({ blob })
          setVerifiedNativePdf(true)
          setOpeningNative(true)
          try {
            await openNativePdf(blob, name)
            if (active) {
              setOpeningNative(false)
              onCloseRef.current()
            }
          } catch {
            if (active) {
              setOpeningNative(false)
              setErrorKey('preview.openPdfFailed')
            }
          }
          return
        }
        if (navigator.pdfViewerEnabled === false) {
          setFile({ blob })
          setErrorKey('preview.pdfUnavailable')
          return
        }
        // Only PDF bytes with an explicit MIME type reach the browser's PDF
        // viewer. An iframe sandbox blocks that viewer in Chrome.
        url = URL.createObjectURL(new Blob([blob], { type: 'application/pdf' }))
        setFile({ blob, url })
      } else {
        const text = await blob.slice(0, 1024 * 1024).text()
        if (active) setFile({ blob, text, truncated: blob.size > 1024 * 1024 })
      }
    }).catch(() => { if (active) setErrorKey('preview.loadFailed') })
    return () => { active = false; activeRef.current = false; if (url) URL.revokeObjectURL(url) }
  }, [href, name, fetchBlob, isPdf, useNativePdf])

  async function handleRetryNativeOpen() {
    if (!file || !verifiedNativePdf || openingNative) return
    setErrorKey(null)
    setOpeningNative(true)
    try {
      await openNativePdf(file.blob, name)
      if (activeRef.current) {
        setOpeningNative(false)
        onCloseRef.current()
      }
    } catch {
      if (activeRef.current) {
        setOpeningNative(false)
        setErrorKey('preview.openPdfFailed')
      }
    }
  }

  return <Sheet title={name} label={t('preview.label', { name })} onClose={onClose}>
    <div className="file-preview-body">
      {errorKey && <p role="alert">{t(errorKey)}</p>}
      {!file && !errorKey && <p role="status">{t('preview.loading')}</p>}
      {openingNative && <p role="status">{t('preview.openingNative')}</p>}
      {file && !openingNative && <>
        <div className="file-preview-actions">
          {verifiedNativePdf && (
            <button type="button" className="message-action" onClick={() => void handleRetryNativeOpen()}>
              {t('preview.openNative')}
            </button>
          )}
          <button
            type="button"
            className="message-action"
            onClick={() => void triggerBlobDownload(file.blob, name).catch(() => setErrorKey('preview.loadFailed'))}
          >
            {t('preview.download', { name })}
          </button>
        </div>
        {file.url ? <iframe className="file-preview-frame" title={name} src={file.url} /> : file.text !== undefined && <pre className="file-preview-text">{file.truncated ? file.text + t('preview.truncated') : file.text}</pre>}
      </>}
    </div>
  </Sheet>
}
