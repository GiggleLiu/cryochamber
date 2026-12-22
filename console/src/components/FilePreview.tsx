import { useEffect, useState } from 'react'
import { Sheet } from './Sheet'
import { triggerBlobDownload } from '../lib/download'
import { useI18n, type MessageKey } from '../lib/i18n'

export function FilePreview({ href, name, fetchBlob, onClose }: {
  href: string; name: string; fetchBlob: (url: string) => Promise<Blob>; onClose: () => void
}) {
  const { t } = useI18n()
  const [file, setFile] = useState<{ blob: Blob; url?: string; text?: string; truncated?: boolean } | null>(null)
  const [errorKey, setErrorKey] = useState<MessageKey | null>(null)
  useEffect(() => {
    let active = true
    let url: string | undefined
    void fetchBlob(href).then(async blob => {
      if (!active) return
      if (/\.pdf$/i.test(name)) {
        const header = await blob.slice(0, 5).text()
        if (!active) return
        if (header !== '%PDF-' || navigator.pdfViewerEnabled === false) {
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
    return () => { active = false; if (url) URL.revokeObjectURL(url) }
  }, [href, name, fetchBlob])
  return <Sheet title={name} label={t('preview.label', { name })} onClose={onClose}>
    <div className="file-preview-body">
      {errorKey && <p role="alert">{t(errorKey)}</p>}
      {!file && !errorKey && <p role="status">{t('preview.loading')}</p>}
      {file && <>
        <button className="message-action" onClick={() => triggerBlobDownload(file.blob, name)}>{t('preview.download', { name })}</button>
        {file.url ? <iframe className="file-preview-frame" title={name} src={file.url} /> : file.text !== undefined && <pre className="file-preview-text">{file.truncated ? file.text + t('preview.truncated') : file.text}</pre>}
      </>}
    </div>
  </Sheet>
}
