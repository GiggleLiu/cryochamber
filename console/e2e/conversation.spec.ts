import { expect, test } from '@playwright/test'
import { mockHub, signIn } from './fixtures'

const BASE_MSG = {
  id: 'msg-root',
  direction: 'outbox',
  from: 'Research Agent',
  subject: '',
  body: 'Hello',
  timestamp: '2026-08-14T08:00:00',
  is_question: false,
}

test('a CSV preview escapes file content and restores focus after Escape', async ({ page }) => {
  const fileMessage = {
    ...BASE_MSG,
    body: '[results.csv](</api/chambers/cham-a/files/results.csv> "attachment:35")',
  }
  await mockHub(page, { chambers: [{ id: 'cham-a', name: 'qec-decoders' }] })
  await page.route('**/api/chambers/cham-a/messages*', (route) =>
    route.fulfill({ json: { messages: [fileMessage], next: null } }),
  )
  await page.route('**/api/chambers/cham-a/files/results.csv', (route) =>
    route.fulfill({
      contentType: 'text/csv',
      body: 'name,value\n<script>alert("unsafe")</script>,7',
    }),
  )
  await signIn(page)
  await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()

  const preview = page.getByRole('button', { name: 'Preview results.csv' })
  await preview.click()
  const dialog = page.getByRole('dialog', { name: 'Preview results.csv' })
  await expect(dialog).toBeVisible()
  await expect(dialog.locator('.file-preview-text')).toContainText('<script>alert("unsafe")</script>')
  await expect(dialog.locator('script')).toHaveCount(0)

  await page.keyboard.press('Escape')
  await expect(dialog).toHaveCount(0)
  await expect(page.getByRole('button', { name: 'Preview results.csv' })).toBeFocused()
})

test('unsafe or unsupported PDFs fall back to download without creating a frame', async ({ page }) => {
  await page.addInitScript(() => {
    Object.defineProperty(Navigator.prototype, 'pdfViewerEnabled', {
      configurable: true,
      get: () => false,
    })
  })
  const fileMessage = {
    ...BASE_MSG,
    id: 'pdf-files',
    body: [
      '[fake.pdf](</api/chambers/cham-a/files/fake.pdf> "attachment:31")',
      '[valid.pdf](</api/chambers/cham-a/files/valid.pdf> "attachment:9")',
    ].join('\n\n'),
  }
  await mockHub(page, { chambers: [{ id: 'cham-a', name: 'qec-decoders' }] })
  await page.route('**/api/chambers/cham-a/messages*', (route) =>
    route.fulfill({ json: { messages: [fileMessage], next: null } }),
  )
  await page.route('**/api/chambers/cham-a/files/fake.pdf', (route) =>
    route.fulfill({
      contentType: 'application/pdf',
      body: '<html><script>alert("unsafe")</script>',
    }),
  )
  await page.route('**/api/chambers/cham-a/files/valid.pdf', (route) =>
    route.fulfill({
      contentType: 'application/octet-stream',
      body: '%PDF-1.4\n',
    }),
  )
  await signIn(page)
  await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()

  await page.getByRole('button', { name: 'Preview fake.pdf' }).click()
  const fakeDialog = page.getByRole('dialog', { name: 'Preview fake.pdf' })
  await expect(fakeDialog.getByRole('alert')).toContainText('PDF preview is unavailable')
  await expect(fakeDialog.getByRole('button', { name: 'Download fake.pdf' })).toBeVisible()
  await expect(fakeDialog.locator('iframe, script')).toHaveCount(0)
  await page.keyboard.press('Escape')
  await expect(fakeDialog).toHaveCount(0)

  await page.getByRole('button', { name: 'Preview valid.pdf' }).click()
  const validDialog = page.getByRole('dialog', { name: 'Preview valid.pdf' })
  await expect(validDialog.getByRole('alert')).toContainText('PDF preview is unavailable')
  await expect(validDialog.getByRole('button', { name: 'Download valid.pdf' })).toBeVisible()
  await expect(validDialog.locator('iframe')).toHaveCount(0)
})

test('the composer grows without a scrollbar until its height cap', async ({ page }) => {
  await mockHub(page, { chambers: [{ id: 'cham-a', name: 'qec-decoders' }] })
  await signIn(page)
  await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()
  await page.getByRole('button', { name: 'Switch to keyboard' }).click()
  const box = page.getByRole('textbox', { name: 'Message' })
  await page.evaluate(() => document.fonts.ready)
  const size = () =>
    box.evaluate((element) => ({
      clientHeight: element.clientHeight,
      scrollHeight: element.scrollHeight,
    }))

  await expect.poll(async () => { const s = await size(); return s.scrollHeight - s.clientHeight }).toBeLessThanOrEqual(0)
  await box.fill('short draft')
  await expect.poll(async () => { const s = await size(); return s.scrollHeight - s.clientHeight }).toBeLessThanOrEqual(0)
  await box.fill('one\ntwo\nthree')
  await expect.poll(async () => { const s = await size(); return s.scrollHeight - s.clientHeight }).toBeLessThanOrEqual(0)

  await page.getByRole('button', { name: 'Back' }).click()
  await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()
  const restored = page.getByRole('textbox', { name: 'Message' })
  await expect(restored).toHaveValue('one\ntwo\nthree')
  await expect.poll(() => restored.evaluate((element) => element.scrollHeight - element.clientHeight)).toBeLessThanOrEqual(0)

  await restored.fill(Array.from({ length: 20 }, (_, i) => `line ${i + 1}`).join('\n'))
  await expect.poll(() => restored.evaluate((element) => element.scrollHeight - element.clientHeight)).toBeGreaterThan(0)
})

test('display math contains tall glyphs and scrolls only when it is wide', async ({ page }) => {
  const messages = [
    { ...BASE_MSG, id: 'math-ordinary', body: 'Ordinary\n\n$$x^2 + y^2 = z^2$$' },
    { ...BASE_MSG, id: 'math-tall', body: 'Tall\n\n$$\\frac{\\displaystyle \\int_0^\\infty e^{-x^2} \\, dx}{\\displaystyle \\sum_{n=1}^\\infty n^{-2}}$$' },
    { ...BASE_MSG, id: 'math-wide', body: `Wide\n\n$$${Array.from({ length: 30 }, (_, i) => `x_{${i + 1}}`).join(' + ')}$$` },
  ]
  await mockHub(page, { chambers: [{ id: 'cham-a', name: 'qec-decoders' }] })
  await page.route('**/api/chambers/cham-a/messages*', (route) =>
    route.fulfill({ json: { messages, next: null } }),
  )
  await signIn(page)
  await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()

  async function geometry(id: string) {
    const display = page.locator(`#thread-${id} .katex-display`)
    await expect(display).toBeVisible()
    await page.evaluate(() => document.fonts.ready)
    await expect.poll(() => display.evaluate((element) => getComputedStyle(element).overflowY)).toBe('hidden')
    return display.evaluate((element) => {
      const outer = element.getBoundingClientRect()
      const glyphs = Array.from(element.querySelectorAll('.mord'))
        .map((glyph) => glyph.getBoundingClientRect())
        .filter((box) => box.width > 0 && box.height > 0)
      return {
        clientWidth: element.clientWidth,
        scrollWidth: element.scrollWidth,
        scrollHeight: element.scrollHeight,
        clientHeight: element.clientHeight,
        overflowX: getComputedStyle(element).overflowX,
        overflowY: getComputedStyle(element).overflowY,
        glyphTop: Math.min(...glyphs.map((box) => box.top)),
        glyphBottom: Math.max(...glyphs.map((box) => box.bottom)),
        top: outer.top,
        bottom: outer.bottom,
      }
    })
  }

  for (const id of ['math-ordinary', 'math-tall']) {
    const box = await geometry(id)
    expect(box.overflowY).toBe('hidden')
    expect(box.scrollHeight - box.clientHeight).toBeLessThanOrEqual(1)
    expect(box.glyphTop).toBeGreaterThanOrEqual(box.top - 1)
    expect(box.glyphBottom).toBeLessThanOrEqual(box.bottom + 1)
  }
  const wide = await geometry('math-wide')
  expect(wide.overflowX).toBe('auto')
  expect(wide.overflowY).toBe('hidden')
  expect(wide.scrollWidth).toBeGreaterThan(wide.clientWidth)
})
