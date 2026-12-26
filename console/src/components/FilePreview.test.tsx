import { render, screen, waitFor } from '@testing-library/react'
import userEvent from '@testing-library/user-event'
import { FilePreview } from './FilePreview'

declare global {
  interface Window {
    __TAURI_INTERNALS__?: unknown
    __TAURI__?: {
      core: {
        invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>
      }
    }
  }
}

const originalCreateObjectURL = URL.createObjectURL
const originalRevokeObjectURL = URL.revokeObjectURL
const originalPdfViewerDesc = Object.getOwnPropertyDescriptor(Navigator.prototype, 'pdfViewerEnabled')

function setPdfViewerEnabled(value: boolean) {
  Object.defineProperty(Navigator.prototype, 'pdfViewerEnabled', {
    configurable: true,
    get: () => value,
  })
}

function stubTauri(invoke: (cmd: string, args?: Record<string, unknown>) => Promise<unknown>) {
  window.__TAURI_INTERNALS__ = {}
  window.__TAURI__ = { core: { invoke } }
}

beforeEach(() => {
  URL.createObjectURL = vi.fn(() => 'blob:mock-pdf') as typeof URL.createObjectURL
  URL.revokeObjectURL = vi.fn() as typeof URL.revokeObjectURL
})

afterEach(() => {
  delete window.__TAURI_INTERNALS__
  delete window.__TAURI__
  URL.createObjectURL = originalCreateObjectURL
  URL.revokeObjectURL = originalRevokeObjectURL
  if (originalPdfViewerDesc) {
    Object.defineProperty(Navigator.prototype, 'pdfViewerEnabled', originalPdfViewerDesc)
  } else {
    delete (Navigator.prototype as { pdfViewerEnabled?: boolean }).pdfViewerEnabled
  }
  vi.restoreAllMocks()
})

function pdfBlob(content: string): Promise<Blob> {
  return new Response(content, { headers: { 'Content-Type': 'application/pdf' } }).blob()
}

describe('FilePreview', () => {
  test('in Tauri mode, opens a valid PDF in the native viewer and closes without an iframe', async () => {
    setPdfViewerEnabled(false)
    const invoke = vi.fn(async () => undefined)
    stubTauri(invoke)
    const onClose = vi.fn()
    const fetchBlob = vi.fn(() => pdfBlob('%PDF-1.4\nhello'))

    render(
      <FilePreview
        href="/api/chambers/cham-a/files/paper.pdf"
        name="paper.pdf"
        fetchBlob={fetchBlob}
        onClose={onClose}
      />,
    )

    await waitFor(() =>
      expect(invoke).toHaveBeenCalledWith('open_pdf_file', {
        filename: 'paper.pdf',
        dataB64: btoa('%PDF-1.4\nhello'),
      }),
    )
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
    expect(document.querySelector('iframe')).toBeNull()
  })

  test('in Tauri mode, rejects spoofed non-PDF bytes without invoking native open', async () => {
    const invoke = vi.fn(async () => undefined)
    stubTauri(invoke)
    const onClose = vi.fn()
    const fetchBlob = vi.fn(() => pdfBlob('<html><script>alert(1)</script>'))

    render(
      <FilePreview
        href="/api/chambers/cham-a/files/fake.pdf"
        name="fake.pdf"
        fetchBlob={fetchBlob}
        onClose={onClose}
      />,
    )

    expect(await screen.findByRole('alert')).toHaveTextContent(/PDF preview is unavailable/i)
    expect(invoke).not.toHaveBeenCalled()
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Download fake.pdf' })).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'Open in PDF viewer' })).toBeNull()
    expect(document.querySelector('iframe')).toBeNull()
  })

  test('in Tauri mode, keeps the sheet open with retry and download when native open fails', async () => {
    const invoke = vi
      .fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>()
      .mockRejectedValueOnce(new Error('no viewer'))
      .mockResolvedValueOnce(undefined)
    stubTauri(invoke)
    const onClose = vi.fn()
    const fetchBlob = vi.fn(() => pdfBlob('%PDF-1.7\ndata'))

    render(
      <FilePreview
        href="/api/chambers/cham-a/files/report.pdf"
        name="report.pdf"
        fetchBlob={fetchBlob}
        onClose={onClose}
      />,
    )

    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not open this PDF/i)
    expect(onClose).not.toHaveBeenCalled()
    expect(screen.getByRole('button', { name: 'Download report.pdf' })).toBeInTheDocument()

    await userEvent.click(screen.getByRole('button', { name: 'Open in PDF viewer' }))
    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(2))
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
  })

  test('does not invoke native open if unmounted while fetchBlob is still pending', async () => {
    const invoke = vi.fn(async () => undefined)
    stubTauri(invoke)
    let resolveBlob!: (blob: Blob) => void
    const fetchBlob = vi.fn(
      () =>
        new Promise<Blob>((resolve) => {
          resolveBlob = resolve
        }),
    )

    const { unmount } = render(
      <FilePreview
        href="/api/chambers/cham-a/files/late.pdf"
        name="late.pdf"
        fetchBlob={fetchBlob}
        onClose={vi.fn()}
      />,
    )

    unmount()
    resolveBlob(await pdfBlob('%PDF-1.4\nlate'))
    await new Promise((r) => setTimeout(r, 20))
    expect(invoke).not.toHaveBeenCalled()
  })

  test('in browser mode, renders an iframe for a valid PDF without invoking Tauri', async () => {
    setPdfViewerEnabled(true)
    const fetchBlob = vi.fn(() => pdfBlob('%PDF-1.4\nbrowser'))

    render(
      <FilePreview
        href="/api/chambers/cham-a/files/browser.pdf"
        name="browser.pdf"
        fetchBlob={fetchBlob}
        onClose={vi.fn()}
      />,
    )

    const frame = await screen.findByTitle('browser.pdf')
    expect(frame.tagName).toBe('IFRAME')
    expect(frame).toHaveAttribute('src', 'blob:mock-pdf')
  })

  test('in Tauri mode, keeps Open in PDF viewer retryable after a failed Download attempt', async () => {
    const invoke = vi
      .fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>()
      .mockRejectedValueOnce(new Error('no viewer'))
      .mockResolvedValueOnce(undefined)
    stubTauri(invoke)
    URL.createObjectURL = vi.fn(() => {
      throw new Error('download failed')
    }) as typeof URL.createObjectURL
    const onClose = vi.fn()
    const fetchBlob = vi.fn(() => pdfBlob('%PDF-1.7\ndata'))

    render(
      <FilePreview
        href="/api/chambers/cham-a/files/retry.pdf"
        name="retry.pdf"
        fetchBlob={fetchBlob}
        onClose={onClose}
      />,
    )

    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not open this PDF/i)
    await userEvent.click(screen.getByRole('button', { name: 'Download retry.pdf' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not load this file/i)

    await userEvent.click(screen.getByRole('button', { name: 'Open in PDF viewer' }))
    await waitFor(() => expect(invoke).toHaveBeenCalledTimes(2))
    await waitFor(() => expect(onClose).toHaveBeenCalledTimes(1))
  })

  test('in Tauri mode, never shows Open in PDF viewer for a rejected non-PDF even after failed Download', async () => {
    const invoke = vi.fn(async () => undefined)
    stubTauri(invoke)
    URL.createObjectURL = vi.fn(() => {
      throw new Error('download failed')
    }) as typeof URL.createObjectURL
    const fetchBlob = vi.fn(() => pdfBlob('<html>not a pdf</html>'))

    render(
      <FilePreview
        href="/api/chambers/cham-a/files/spoof.pdf"
        name="spoof.pdf"
        fetchBlob={fetchBlob}
        onClose={vi.fn()}
      />,
    )

    expect(await screen.findByRole('alert')).toHaveTextContent(/PDF preview is unavailable/i)
    await userEvent.click(screen.getByRole('button', { name: 'Download spoof.pdf' }))
    expect(await screen.findByRole('alert')).toHaveTextContent(/Could not load this file/i)
    expect(screen.queryByRole('button', { name: 'Open in PDF viewer' })).toBeNull()
    expect(invoke).not.toHaveBeenCalled()
  })
})
