import { test, expect, type Page } from '@playwright/test'
import { mockHub, signIn } from './fixtures'

/** Mirrors `--col-max` in styles.css: the widest a reading column ever gets. */
const COL_MAX = 800

test('sheets contain keyboard focus and Escape restores the opener', async ({ page }) => {
  await mockHub(page)
  await signIn(page)
  const opener = page.getByRole('button', { name: 'Settings', exact: true })
  await opener.click()
  const sheet = page.getByRole('dialog', { name: 'Settings', exact: true })
  await expect(sheet).toBeVisible()
  // Even a programmatic attempt to focus the background is refused.
  await opener.evaluate(el => el.focus())
  await expect(sheet.getByRole('button', { name: 'Close' })).toBeFocused()
  for (let i = 0; i < 20; i++) {
    await page.keyboard.press(i < 10 ? 'Tab' : 'Shift+Tab')
    // Chromium may put focus in browser chrome at the end of a tab cycle,
    // represented by body. It must never focus a background page control.
    expect(await sheet.evaluate(el =>
      el.contains(document.activeElement) || document.activeElement === document.body,
    )).toBe(true)
  }
  await page.keyboard.press('Escape')
  await expect(sheet).toHaveCount(0)
  await expect(opener).toBeFocused()
})

test('token login → projects → conversation → send', async ({ page }) => {
  const sent: unknown[] = []
  await mockHub(page, { chambers: [{ id: 'cham-a', name: 'qec-decoders' }] })
  await page.route('**/api/chambers/cham-a/send', (r) => {
    sent.push(JSON.parse(r.request().postData() ?? 'null'))
    return r.fulfill({ json: { ok: true, id: 'inbox/2026-08-16T10-00-00_human_1.md' } })
  })

  await signIn(page)

  await expect(page.locator('.stream-card', { hasText: 'qec-decoders' })).toBeVisible()
  await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()

  await expect(page.getByText('Decoder sweep complete')).toBeVisible()
  await page.getByRole('button', { name: 'Switch to keyboard' }).click()
  await page.getByRole('textbox').fill('run the next batch')
  await page.getByRole('button', { name: /^send$/i }).click()
  await expect(page.getByRole('textbox')).toHaveValue('')
  // No `from`: the hub stamps the sender on what it receives.
  await expect.poll(() => sent).toEqual([{ body: 'run the next batch' }])
})

test.describe('phone layout contract', () => {
  test.use({ viewport: { width: 390, height: 844 } })

  test('nothing overflows sideways and every control is thumb-sized', async ({ page }) => {
    await mockHub(page)
    await signIn(page)
    await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()
    await expect(page.getByText('Decoder sweep complete')).toBeVisible()

    // Wide code lines and a four-column table must scroll inside their own
    // container, never widen the page.
    const scrollers = page.locator('.message-body pre, .message-body table')
    await expect(scrollers).toHaveCount(2)
    const overflow = await page.evaluate(() => {
      const doc = document.documentElement
      return { scrollWidth: doc.scrollWidth, clientWidth: doc.clientWidth }
    })
    expect(overflow.scrollWidth).toBeLessThanOrEqual(overflow.clientWidth)

    for (const scroller of await scrollers.all()) {
      // Markdown decoration can replace these nodes during measurement.
      await expect.poll(async () => (await scroller.boundingBox())?.width)
        .toBeLessThanOrEqual(390)
    }

    // Bar actions and composer controls carry a 44px touch target.
    const controls = page.locator('.icon-btn, .send-btn, .stream-card, .mention-option')
    for (const control of await controls.all()) {
      const box = await control.boundingBox()
      expect(box!.height, await control.getAttribute('aria-label')).toBeGreaterThanOrEqual(44)
      expect(box!.width).toBeGreaterThanOrEqual(44)
    }
  })

  test('the projects list does not overflow either', async ({ page }) => {
    await mockHub(page)
    await signIn(page)
    await expect(page.locator('.stream-card', { hasText: 'qec-decoders' })).toBeVisible()
    const overflow = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }))
    expect(overflow.scrollWidth).toBeLessThanOrEqual(overflow.clientWidth)
  })
})

test.describe('desktop layout contract', () => {
  test.use({ viewport: { width: 1440, height: 900 } })

  /** The column's width and its gutters, measured against the box that holds
   * it. Measuring against the container's `clientWidth` (not the viewport)
   * keeps a classic scrollbar from reading as a centering bug. */
  async function column(page: Page, selector: string, container: string) {
    return page.evaluate(([sel, cont]) => {
      const el = document.querySelector(sel!)!.getBoundingClientRect()
      const box = document.querySelector(cont!)!
      const outer = box.getBoundingClientRect()
      return {
        width: el.width,
        left: el.left - outer.left,
        right: outer.left + box.clientWidth - el.right,
      }
    }, [selector, container])
  }

  /** Clamped to the reading column and optically centred inside it. */
  function expectCentred({ width, left, right }: { width: number; left: number; right: number }) {
    expect(width).toBeLessThanOrEqual(COL_MAX + 1)
    expect(left).toBeGreaterThan(100)
    expect(Math.abs(left - right)).toBeLessThanOrEqual(2)
  }

  test('the conversation is a centred reading column, not a full-width smear', async ({ page }) => {
    await mockHub(page)
    await signIn(page)
    await page.locator('.stream-card', { hasText: 'qec-decoders' }).click()
    await expect(page.getByText('Decoder sweep complete')).toBeVisible()

    const overflow = await page.evaluate(() => ({
      scrollWidth: document.documentElement.scrollWidth,
      clientWidth: document.documentElement.clientWidth,
    }))
    expect(overflow.scrollWidth).toBeLessThanOrEqual(overflow.clientWidth)

    // Messages, and the composer that answers them, share one column.
    expectCentred(await column(page, '.msg-row', '.message-scroll'))
    expectCentred(await column(page, '.composer', '.composer-dock'))

    // The dock itself still spans the window: the chrome is full-bleed, only
    // the content inside it is clamped.
    const dock = await page.locator('.composer-dock').boundingBox()
    expect(dock!.width).toBe(1440)
  })

  test('the projects list is a centred rail', async ({ page }) => {
    await mockHub(page)
    await signIn(page)
    await expect(page.locator('.stream-card', { hasText: 'qec-decoders' })).toBeVisible()
    expectCentred(await column(page, '.stream-list', '.projects-scroll'))
  })
})
