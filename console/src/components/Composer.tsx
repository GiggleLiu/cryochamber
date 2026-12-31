import { useEffect, useRef, useState } from 'react'
import { useAppStore } from '../store/appStore'
import { draftKey, sendViaOutbox } from '../lib/outbox'
import { accountKey } from '../lib/account'
import { IMAGE_EXT_RE } from '../lib/images'
import { ArrowUp, Keyboard, Mic, Paperclip, Phone } from './Icon'
import { attachmentMarkdown, fileSize } from '../lib/attachments'
import { ApiError, isUnauthorized, type Credentials } from '../api/types'
import { renderUiMessage, useI18n, type UiMessage } from '../lib/i18n'
import { NoticeBanner } from './NoticeBanner'

/** True when this room already holds an unsent text draft or staged files so
 * the voice-first room dock can keep the text composer open without hiding it. */
export function hasSavedDraft(creds: Credentials | null, chamberId: string): boolean {
  try {
    const key = draftKey(creds ? accountKey(creds) : 'app', chamberId)
    if ((localStorage.getItem(key) ?? '').trim().length > 0) return true
    const rawFiles = localStorage.getItem(`${key}.files`)
    if (!rawFiles) return false
    const parsed: unknown = JSON.parse(rawFiles)
    return Array.isArray(parsed) && parsed.length > 0
  } catch {
    return false
  }
}

interface StagedFile {
  id: string
  name: string
  size: number
  file?: File
  preview?: string
  url?: string
  error?: UiMessage
  state: 'queued' | 'uploading' | 'ready' | 'failed'
}

export function hasHardwareKeyboard(): boolean {
  return typeof window.matchMedia === 'function' && window.matchMedia('(hover: hover) and (pointer: fine)').matches
}

export interface VoiceDockProps {
  /** True when the bottom bar is in voice mode (showing the Call pill). */
  active: boolean
  /** Short visible text on the Call pill ("Call", "Call back", "Answer", "Return to call"). */
  label: string
  /** Full accessible name including chamber context (e.g. "Call alpha"). */
  ariaLabel: string
  variant: 'default' | 'urgent' | 'live'
  disabled?: boolean
  /** Set false when keyboard input is unavailable (e.g. legacy visitor hub without feedback API). */
  canSwitchToKeyboard?: boolean
  onCall: () => void
  onModeChange: (voiceMode: boolean) => void
}

export interface ComposerTextMode {
  /** Custom async submitter (e.g. Discuss Visitor private feedback). */
  onSubmit: (text: string) => Promise<void>
  /** Optional Unicode character cap enforced before calling `onSubmit`. */
  maxChars?: number
  inputLabel: string
  placeholder: string
  submitLabel?: string
  allowAttachments?: boolean
  sentMessage?: UiMessage
  tooLongMessage?: UiMessage
  errorFallbackMessage?: UiMessage
}

/** The key remounts drafts and upload state when switching conversations. */
export function Composer({
  chamberId,
  voiceDock,
  textMode,
  allowAttachments,
  pendingInsert,
  pendingFiles,
  onPendingFilesConsumed,
  onUserActivity,
}: {
  chamberId: string
  voiceDock?: VoiceDockProps
  textMode?: ComposerTextMode
  allowAttachments?: boolean
  pendingInsert?: { id: number; text: string } | null
  pendingFiles?: { id: number; files: File[]; notice?: UiMessage | null } | null
  onPendingFilesConsumed?: (id: number) => void
  onUserActivity?: () => void
}) {
  const creds = useAppStore(s => s.creds)
  const account = creds ? accountKey(creds) : 'app'
  const key = draftKey(account, chamberId)
  return (
    <DraftComposer
      key={key}
      chamberId={chamberId}
      storageKey={key}
      voiceDock={voiceDock}
      textMode={textMode}
      allowAttachments={allowAttachments}
      pendingInsert={pendingInsert}
      pendingFiles={pendingFiles}
      onPendingFilesConsumed={onPendingFilesConsumed}
      onUserActivity={onUserActivity}
    />
  )
}

function DraftComposer({
  chamberId,
  storageKey,
  voiceDock,
  textMode,
  allowAttachments: allowAttachmentsProp,
  pendingInsert,
  pendingFiles,
  onPendingFilesConsumed,
  onUserActivity,
}: {
  chamberId: string
  storageKey: string
  voiceDock?: VoiceDockProps
  textMode?: ComposerTextMode
  allowAttachments?: boolean
  pendingInsert?: { id: number; text: string } | null
  pendingFiles?: { id: number; files: File[]; notice?: UiMessage | null } | null
  onPendingFilesConsumed?: (id: number) => void
  onUserActivity?: () => void
}) {
  const { locale, t } = useI18n()
  const client = useAppStore(s => s.client)
  const allowAttachments = textMode
    ? textMode.allowAttachments === true
    : allowAttachmentsProp !== false
  const [text, setText] = useState(() => (textMode ? '' : (localStorage.getItem(storageKey) ?? '')))
  const [files, setFiles] = useState<StagedFile[]>(() => {
    if (!allowAttachments) return []
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(`${storageKey}.files`) ?? '[]')
      return Array.isArray(saved) ? saved.filter((f): f is StagedFile =>
        f && typeof f.id === 'string' && typeof f.name === 'string' && typeof f.size === 'number'
        && typeof f.url === 'string' && f.url.startsWith('/api/chambers/') && f.state === 'ready') : []
    } catch { return [] }
  })
  const [notice, setNotice] = useState<UiMessage | null>(null)
  const [statusMessage, setStatusMessage] = useState<UiMessage | null>(null)
  const [submitting, setSubmitting] = useState(false)
  const [isDrop, setIsDrop] = useState(false)
  const ta = useRef<HTMLTextAreaElement>(null)
  const modeBtn = useRef<HTMLButtonElement>(null)
  const focusNext = useRef<'textarea' | 'mode' | null>(null)
  const input = useRef<HTMLInputElement>(null)
  const alive = useRef(true)
  const busy = useRef(false)
  const previews = useRef(new Set<string>())
  const textRef = useRef(text)
  textRef.current = text
  const draftDirtyRef = useRef(false)
  const draftTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null)
  const lastInsertIdRef = useRef<number>(0)
  const lastFilesIdRef = useRef<number>(0)
  const pending = submitting || files.some(f => f.state !== 'ready')
  const voiceActive = Boolean(voiceDock?.active)

  useEffect(() => {
    if (!pendingFiles || pendingFiles.id === lastFilesIdRef.current) return
    lastFilesIdRef.current = pendingFiles.id
    if (allowAttachments && pendingFiles.files.length > 0) {
      addFiles(pendingFiles.files)
    }
    if (pendingFiles.notice) {
      setNotice((cur) => cur ?? pendingFiles.notice!)
    }
    onPendingFilesConsumed?.(pendingFiles.id)
  }, [pendingFiles, allowAttachments, onPendingFilesConsumed])

  useEffect(() => {
    if (!pendingInsert || pendingInsert.id === lastInsertIdRef.current) return
    lastInsertIdRef.current = pendingInsert.id
    draftDirtyRef.current = true
    setText((prev) => {
      const trimmedPrev = prev.trimEnd()
      return trimmedPrev ? `${trimmedPrev}\n\n${pendingInsert.text}` : pendingInsert.text
    })
    focusNext.current = 'textarea'
    if (!voiceActive) {
      queueMicrotask(() => {
        const el = ta.current
        if (!el) return
        el.focus()
        el.setSelectionRange(el.value.length, el.value.length)
      })
    }
  }, [pendingInsert, voiceActive])

  useEffect(() => {
    alive.current = true
    const urls = previews.current
    return () => { alive.current = false; urls.forEach(url => URL.revokeObjectURL(url)) }
  }, [])
  useEffect(() => {
    if (!voiceActive && focusNext.current === 'textarea') {
      focusNext.current = null
      ta.current?.focus()
    } else if (voiceActive && focusNext.current === 'mode') {
      focusNext.current = null
      modeBtn.current?.focus()
    }
  }, [voiceActive])
  // Debounce non-empty draft writes so fast typing avoids synchronous
  // localStorage flushes on every keystroke, while clears and unmounts flush
  // ONLY when this composer actually has dirty edits (never clobbering another
  // tab's newer draft on unmount of an untouched empty composer).
  useEffect(() => {
    if (textMode || !draftDirtyRef.current) return
    if (draftTimerRef.current !== null) {
      clearTimeout(draftTimerRef.current)
      draftTimerRef.current = null
    }
    if (!text) {
      draftDirtyRef.current = false
      try { localStorage.removeItem(storageKey) } catch { /* storage unavailable */ }
      return
    }
    draftTimerRef.current = setTimeout(() => {
      draftTimerRef.current = null
      draftDirtyRef.current = false
      try { localStorage.setItem(storageKey, text) } catch { /* storage unavailable */ }
    }, 150)
  }, [text, storageKey, textMode])
  useEffect(() => {
    if (textMode) return
    const flushDraft = () => {
      if (draftTimerRef.current !== null) {
        clearTimeout(draftTimerRef.current)
        draftTimerRef.current = null
      }
      if (!draftDirtyRef.current) return
      draftDirtyRef.current = false
      try {
        if (textRef.current) localStorage.setItem(storageKey, textRef.current)
        else localStorage.removeItem(storageKey)
      } catch { /* storage unavailable */ }
    }
    window.addEventListener('pagehide', flushDraft)
    return () => {
      window.removeEventListener('pagehide', flushDraft)
      flushDraft()
    }
  }, [storageKey, textMode])
  useEffect(() => {
    if (!allowAttachments) return
    const ready = files.filter(f => f.state === 'ready').map(({ id, name, size, url, state }) => ({ id, name, size, url, state }))
    if (ready.length) localStorage.setItem(`${storageKey}.files`, JSON.stringify(ready))
    else localStorage.removeItem(`${storageKey}.files`)
  }, [allowAttachments, files, storageKey])
  useEffect(() => {
    if (voiceActive || !ta.current) return
    ta.current.style.height = 'auto'
    ta.current.style.height = `${ta.current.scrollHeight + ta.current.offsetHeight - ta.current.clientHeight}px`
  }, [text, voiceActive])

  // One upload at a time uses the existing authenticated transport on web and native.
  useEffect(() => {
    const next = files.find(f => f.state === 'queued')
    if (!next?.file || !client || busy.current) return
    busy.current = true
    setFiles(current => current.map(f => f.id === next.id ? { ...f, state: 'uploading' } : f))
    void client.uploadFile(next.file, chamberId).then(url => {
      if (alive.current) setFiles(current => current.map(f => f.id === next.id ? { ...f, url, file: undefined, state: 'ready' } : f))
    }, (error: unknown) => {
      if (alive.current) setFiles(current => current.map(f => f.id === next.id ? {
        ...f,
        state: 'failed',
        error: error instanceof Error ? { raw: error.message } : { key: 'composer.uploadFailedDefault' },
      } : f))
    }).finally(() => {
      busy.current = false
      if (alive.current) setFiles(current => [...current])
    })
  }, [files, client, chamberId])

  function addFiles(incoming: File[]) {
    if (!incoming.length) return
    setNotice(null)
    const added: StagedFile[] = []
    for (const file of incoming) {
      if (file.size > 25 * 1024 * 1024) { setNotice({ key: 'composer.fileTooLarge', vars: { name: file.name } }); continue }
      if (files.length + added.length >= 10) { setNotice({ key: 'composer.tooManyFiles' }); break }
      const preview = IMAGE_EXT_RE.test(file.name) && !/\.svg$/i.test(file.name) && typeof URL.createObjectURL === 'function'
        ? URL.createObjectURL(file) : undefined
      if (preview) previews.current.add(preview)
      added.push({ id: crypto.randomUUID(), name: file.name, size: file.size, file, preview, state: 'queued' })
    }
    if (added.length > 0) {
      onUserActivity?.()
      setFiles(current => [...current, ...added])
    }
  }

  function remove(file: StagedFile) {
    setFiles(current => current.filter(f => f.id !== file.id))
    if (file.preview) { URL.revokeObjectURL(file.preview); previews.current.delete(file.preview) }
  }

  async function send() {
    if (pending) return
    const trimmed = text.trim()
    if (textMode) {
      if (!trimmed) return
      if (textMode.maxChars && [...trimmed].length > textMode.maxChars) {
        setNotice(textMode.tooLongMessage ?? { key: 'visitor.feedbackTooLong', vars: { max: textMode.maxChars } })
        setStatusMessage(null)
        return
      }
      setSubmitting(true)
      setNotice(null)
      setStatusMessage(null)
      try {
        await textMode.onSubmit(trimmed)
        if (!alive.current) return
        setText('')
        if (textMode.sentMessage) setStatusMessage(textMode.sentMessage)
      } catch (e) {
        if (!alive.current || isUnauthorized(e)) return
        setNotice(
          e instanceof ApiError && e.hubSaid
            ? { raw: e.message }
            : (textMode.errorFallbackMessage ?? { key: 'visitor.feedbackError' }),
        )
      } finally {
        if (alive.current) setSubmitting(false)
      }
      return
    }
    if (!client || (!trimmed && !files.length)) return
    const body = [trimmed, ...files.map(f => attachmentMarkdown(f.name, f.url!, f.size))].filter(Boolean).join('\n\n')
    sendViaOutbox(chamberId, body)
    // Only mark the text draft dirty when text actually changes; clearing an
    // already-empty textarea during an attachment-only send would skip the
    // effect and leave `draftDirtyRef` armed to erase another tab's draft later.
    if (text) {
      draftDirtyRef.current = true
      setText('')
    }
    setFiles([])
    previews.current.forEach(url => URL.revokeObjectURL(url))
    previews.current.clear()
  }

  return <div className={`composer-dock${isDrop ? ' is-drop' : ''}`}
    onDragOver={e => { if (allowAttachments && Array.from(e.dataTransfer.types).includes('Files')) { e.preventDefault(); setIsDrop(true) } }}
    onDragLeave={e => { if (!(e.relatedTarget instanceof Node) || !e.currentTarget.contains(e.relatedTarget)) setIsDrop(false) }}
    onDrop={e => { if (allowAttachments && Array.from(e.dataTransfer.types).includes('Files')) { e.preventDefault(); setIsDrop(false); addFiles(Array.from(e.dataTransfer.files)) } }}>
    {notice && (
      <NoticeBanner compact className="composer-voice-warn" onDismiss={() => setNotice(null)}>
        {renderUiMessage(notice, locale)}
      </NoticeBanner>
    )}
    {statusMessage && (
      <NoticeBanner tone="success" compact className="composer-voice-warn" onDismiss={() => setStatusMessage(null)}>
        {renderUiMessage(statusMessage, locale)}
      </NoticeBanner>
    )}
    {allowAttachments && files.length > 0 && <ul className="staged-files" aria-label={t('composer.attachments')}>
      {files.map(file => <li key={file.id} className="staged-file">
        {file.preview ? <img src={file.preview} alt={file.name} /> : <Paperclip size={22} />}
        <div className="staged-file-info"><strong>{file.name}</strong><small>{fileSize(file.size)}</small>
          {(file.state === 'queued' || file.state === 'uploading') && <span role="status">{t('composer.uploading', { name: file.name })} <progress aria-label={t('composer.uploadingAria', { name: file.name })} /></span>}
          {file.state === 'failed' && <><span role="alert">{t('composer.uploadFailed', { name: file.name, error: renderUiMessage(file.error, locale) ?? '' })}</span>
            <button type="button" onClick={() => setFiles(current => current.map(f => f.id === file.id ? { ...f, state: 'queued', error: undefined } : f))}>{t('composer.retryFile', { name: file.name })}</button></>}
        </div>
        <button type="button" className="attachment-remove" aria-label={t('composer.removeFile', { name: file.name })} onClick={() => remove(file)}>×</button>
      </li>)}
    </ul>}
    {allowAttachments && (
      <input ref={input} type="file" aria-label={t('composer.attachFile')} hidden multiple onChange={e => { addFiles(Array.from(e.target.files ?? [])); e.target.value = '' }} />
    )}
    {voiceDock?.active ? (
      <div className="composer composer-voice">
        {voiceDock.canSwitchToKeyboard !== false && (
          <button
            ref={modeBtn}
            type="button"
            className="icon-btn dock-mode-btn"
            aria-label={t('composer.switchToKeyboard')}
            onClick={() => {
              focusNext.current = 'textarea'
              voiceDock.onModeChange(false)
            }}
          >
            <Keyboard size={21} />
          </button>
        )}
        <button
          type="button"
          className={`voice-call-pill${
            voiceDock.variant === 'live'
              ? ' is-live'
              : voiceDock.variant === 'urgent'
                ? ' is-urgent'
                : ''
          }`}
          aria-label={voiceDock.ariaLabel}
          disabled={voiceDock.disabled}
          onClick={voiceDock.onCall}
        >
          {voiceDock.variant === 'live' ? (
            <span className="voice-live-dot" aria-hidden="true" />
          ) : (
            <Phone size={18} />
          )}
          <span className="voice-talk-label">{voiceDock.label}</span>
        </button>
        {allowAttachments && (
          <button
            type="button"
            className="icon-btn"
            aria-label={t('composer.attachFile')}
            onClick={() => input.current?.click()}
          >
            <Paperclip size={21} />
          </button>
        )}
      </div>
    ) : (
      <div className="composer">
        {voiceDock ? (
          <button
            ref={modeBtn}
            type="button"
            className="icon-btn dock-mode-btn"
            aria-label={t('composer.switchToVoice')}
            onClick={() => {
              focusNext.current = 'mode'
              voiceDock.onModeChange(true)
            }}
          >
            <Mic size={20} />
          </button>
        ) : allowAttachments ? (
          <button
            type="button"
            className="icon-btn"
            aria-label={t('composer.attachFile')}
            onClick={() => input.current?.click()}
          >
            <Paperclip size={21} />
          </button>
        ) : null}
        <textarea ref={ta} rows={1} value={text} disabled={submitting} aria-label={textMode?.inputLabel ?? t('composer.messageLabel')} placeholder={textMode?.placeholder ?? t('composer.placeholder')}
          onFocus={() => onUserActivity?.()}
          onChange={e => { onUserActivity?.(); draftDirtyRef.current = true; setText(e.target.value); if (notice) setNotice(null); if (statusMessage) setStatusMessage(null) }}
          onPaste={e => { if (!allowAttachments) return; onUserActivity?.(); const pasted = Array.from(e.clipboardData.files); if (pasted.length) { e.preventDefault(); addFiles(pasted) } }}
          onKeyDown={e => { if (!e.nativeEvent.isComposing && e.key === 'Enter' && !e.shiftKey && hasHardwareKeyboard()) { e.preventDefault(); void send() } }} />
        {voiceDock && allowAttachments && (
          <button
            type="button"
            className="icon-btn"
            aria-label={t('composer.attachFile')}
            onClick={() => input.current?.click()}
          >
            <Paperclip size={21} />
          </button>
        )}
        <button type="button" className="send-btn" aria-label={textMode?.submitLabel ?? t('common.send')} onClick={() => void send()} disabled={pending || (!text.trim() && !files.length)}><ArrowUp size={21} /></button>
      </div>
    )}
  </div>
}
