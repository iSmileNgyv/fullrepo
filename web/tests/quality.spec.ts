import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'

// Focused checks for the shared design system: keyboard paths, text contrast of the tokens in both
// themes, and horizontal overflow with very long names, commands and branches.

const long = 'platform-ingestion-gateway-' + 'segment-'.repeat(12) + 'end'
const longCommand = 'npm run test:integration -- --grep "' + 'delivery contract '.repeat(20) + '"'

async function signIn(page: Page, name: string) {
  await page.goto(`/auth/callback?fixture=${name}`)
}

function luminance(rgb: string) {
  const [r, g, b] = (rgb.match(/\d+(\.\d+)?/g) ?? ['0', '0', '0']).slice(0, 3).map(Number).map((value) => {
    const c = value / 255
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4
  })
  return 0.2126 * r + 0.7152 * g + 0.0722 * b
}
const contrast = (a: string, b: string) => {
  const [x, y] = [luminance(a), luminance(b)].sort((p, q) => q - p)
  return (x + 0.05) / (y + 0.05)
}

for (const theme of ['light', 'dark'] as const) {
  test(`text tokens meet 4.5:1 in ${theme}`, async ({ browser, baseURL }) => {
    const context = await browser.newContext({ colorScheme: theme, baseURL })
    const page = await context.newPage()
    await signIn(page, `contrast-${theme}`)
    await page.goto('/devices')
    await expect(page.getByRole('heading', { name: 'Devices', exact: true })).toBeVisible()
    const colors = await page.evaluate(() => {
      const probe = document.createElement('span')
      document.body.append(probe)
      const read = (name: string) => { probe.style.color = `var(${name})`; return getComputedStyle(probe).color }
      const values = Object.fromEntries(['--fg', '--muted', '--hint', '--canvas', '--subtle', '--surface', '--accent', '--good', '--bad', '--warn',
        '--good-soft', '--bad-soft', '--warn-soft', '--accent-soft', '--primary', '--primary-fg'].map((name) => [name, read(name)]))
      probe.remove()
      return values
    })
    const pairs: [string, string][] = [
      ['--fg', '--canvas'], ['--muted', '--canvas'], ['--muted', '--subtle'], ['--hint', '--canvas'], ['--hint', '--subtle'],
      ['--accent', '--canvas'], ['--good', '--good-soft'], ['--bad', '--bad-soft'], ['--warn', '--warn-soft'], ['--accent', '--accent-soft'],
      ['--primary-fg', '--primary'],
    ]
    for (const [text, background] of pairs) {
      expect(contrast(colors[text], colors[background]), `${text} on ${background}`).toBeGreaterThanOrEqual(4.5)
    }
    await context.close()
  })
}

test('keyboard: skip link, sidebar, collapsible sections and copy controls work without a mouse', async ({ page }) => {
  await signIn(page, 'keyboard')
  await page.goto('/orbit-api/tasks/ORB-142')
  await expect(page.getByText('Continue in another AI client')).toBeVisible()
  await page.keyboard.press('Tab')
  await expect(page.getByRole('link', { name: 'Skip to content' })).toBeFocused()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/#workspace-main$/)
  // Sidebar links are reachable in order and announce the current page.
  await expect(page.getByRole('navigation', { name: 'Workspace navigation' }).getByRole('link', { name: 'Tasks' }).last()).toHaveAttribute('aria-current', 'page')
  // A collapsible section opens and closes from the keyboard.
  const freshness = page.locator('details').filter({ has: page.locator('summary', { hasText: 'Freshness' }) })
  await freshness.locator('summary').focus()
  await page.keyboard.press('Enter')
  await expect(freshness).not.toHaveAttribute('open', '')
  await page.keyboard.press('Enter')
  await expect(freshness).toHaveAttribute('open', '')
  // The continuation prompt can be focused (it scrolls) and copied with a labelled button.
  await expect(page.getByRole('button', { name: 'Copy continuation prompt' })).toBeVisible()
  await page.getByLabel('Continuation prompt', { exact: true }).focus()
  await expect(page.getByLabel('Continuation prompt', { exact: true })).toBeFocused()
  // Every focusable element on the page has a visible focus style.
  const missing = await page.evaluate(() => [...document.querySelectorAll<HTMLElement>('a[href], button, select, input, summary, [tabindex="0"]')]
    .filter((element) => element.offsetParent !== null)
    .filter((element) => { element.focus(); const style = getComputedStyle(element); return style.outlineStyle === 'none' && style.boxShadow === 'none' })
    .map((element) => element.outerHTML.slice(0, 80)))
  expect(missing).toEqual([])
})

for (const width of [390, 900, 1440]) {
  test(`long names, commands and branches do not overflow at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 })
    await page.route('**/api/repositories', async (route) => {
      const response = await route.fetch()
      const repos = await response.json()
      repos.push({ ...repos[0], id: 99, key: long, name: long, description: long.replaceAll('-', ' ').repeat(3) })
      await route.fulfill({ response, json: repos })
    })
    await page.route('**/api/executions?**', async (route) => {
      const response = await route.fetch()
      const body = await response.json()
      body.executions = body.executions.map((item: Record<string, unknown>) => ({ ...item, command: longCommand }))
      await route.fulfill({ response, json: body })
    })
    await page.route('**/api/workspaces?**', async (route) => {
      const response = await route.fetch()
      const body = await response.json()
      body.workspaces = body.workspaces.map((item: { source: Record<string, unknown> }) => ({ ...item, source: { ...item.source, branch: `ai/${long}` } }))
      await route.fulfill({ response, json: body })
    })
    await signIn(page, `overflow-${width}`)
    for (const path of ['/', '/executions', '/workspaces']) {
      await page.goto(path)
      await expect(page.locator('h1')).toBeVisible()
      await expect(page.locator('[role="status"]:visible')).toHaveCount(0)
      expect(await page.evaluate(() => document.documentElement.scrollWidth), path).toBe(width)
    }
  })
}
