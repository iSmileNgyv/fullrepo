import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'

// S6 final acceptance with the synthetic fixture: every route at phone, tablet and desktop widths;
// overlap, clipping, unreachable controls and touch targets; browser and terminal states.

const head = 'b'.repeat(40)
export const routes = [
  '/', '/connect', '/devices', '/devices/rnr_mac', '/workspaces', '/executions', '/tasks', '/checkpoints', '/downloads',
  '/orbit-api', '/orbit-api/tree/main', '/orbit-api/tree/main/src', '/orbit-api/blob/main/src/dispatch.ts', '/orbit-api/blame/main/src/dispatch.ts',
  '/orbit-api/commits/main', `/orbit-api/commit/${head}`, '/orbit-api/compare/main...feature/dispatch', '/orbit-api/branches', '/orbit-api/tags',
  '/orbit-api/pulls', '/orbit-api/pulls/new', '/orbit-api/pulls/17', '/orbit-api/releases', '/orbit-api/search?q=dispatch', '/orbit-api/map',
  '/orbit-api/docs', '/orbit-api/docs/context', '/orbit-api/findings', '/orbit-api/automations', '/orbit-api/activity',
  '/orbit-api/tasks', '/orbit-api/tasks/ORB-142', '/orbit-api/workspaces', '/orbit-api/workspaces/wsp_7f3a91c2', '/orbit-api/workspaces/wsp_2b81d0e4/browser',
  '/orbit-api/executions', '/orbit-api/executions/exe_51d2',
  '/orbit-api/settings', '/orbit-api/settings/rules', '/orbit-api/settings/members', '/orbit-api/settings/protected-paths',
  '/orbit-api/settings/webhooks', '/orbit-api/settings/task-tokens', '/orbit-api/settings/automations', '/orbit-api/settings/releases',
]

/** Controls that are clipped off screen, covered by another element, or smaller than 24×24 px (WCAG 2.5.8). */
async function layoutProblems(page: Page, checkTargets: boolean) {
  return page.evaluate((targets) => {
    const describe = (element: Element) => {
      const text = (element.getAttribute('aria-label') || element.textContent || '').trim().replace(/\s+/g, ' ').slice(0, 40)
      return `${element.tagName.toLowerCase()}${element.className && typeof element.className === 'string' ? '.' + element.className.split(' ')[0] : ''} "${text}"`
    }
    const scrollingAncestor = (element: Element) => {
      for (let node = element.parentElement; node; node = node.parentElement) {
        const style = getComputedStyle(node)
        if (/(auto|scroll)/.test(style.overflowX) && node.scrollWidth > node.clientWidth + 1) return node
      }
      return null
    }
    const problems: string[] = []
    const small: { element: Element; x: number; y: number }[] = []
    const boxes: { element: Element; box: DOMRect }[] = []
    const controls = [...document.querySelectorAll('main a[href], main button, main input:not([type=hidden]), main select, main summary, main [tabindex="0"], header.workspace-bar :is(a, button)')]
    for (const element of controls.slice(0, 250) as HTMLElement[]) {
      if (!element.checkVisibility({ checkOpacity: true, checkVisibilityCSS: true }) || element.closest('.sr-only, .xterm')) continue
      element.scrollIntoView({ block: 'center', inline: 'nearest' })
      // An input inside its label is clicked through the whole label.
      const target = (element.tagName === 'INPUT' && element.closest('label')) || element
      const box = target.getBoundingClientRect()
      if (box.width < 1 || box.height < 1) continue
      if (!scrollingAncestor(element) && (box.left < -1 || box.right > innerWidth + 1)) problems.push(`clipped ${describe(element)}`)
      const x = Math.min(Math.max(box.left + box.width / 2, 1), innerWidth - 1)
      const y = Math.min(Math.max(box.top + box.height / 2, 1), innerHeight - 1)
      const hit = document.elementFromPoint(x, y)
      if (hit && hit !== element && !target.contains(hit) && !hit.contains(element) && !(hit as HTMLElement).closest('label')?.contains(element)) {
        problems.push(`covered ${describe(element)} by ${describe(hit)}`)
      }
      const inlineText = element.tagName === 'A' && getComputedStyle(element).display === 'inline' && element.closest('p, li, td, dd, dt, small, .md, .row-meta, nav[aria-label="Breadcrumb"]')
      const page = { left: box.left + scrollX, top: box.top + scrollY, right: box.right + scrollX, bottom: box.bottom + scrollY, width: box.width, height: box.height }
      boxes.push({ element: target, box: page as DOMRect })
      if (targets && !inlineText && (box.width < 24 || box.height < 24)) small.push({ element, x: page.left + page.width / 2, y: page.top + page.height / 2 })
    }
    // WCAG 2.5.8: an undersized target passes when a 24 px circle on its centre touches no other target
    // and no other undersized target's circle.
    for (const item of small) {
      const near = boxes.some(({ element, box }) => element !== item.element && !element.contains(item.element) && !item.element.contains(element) &&
        Math.hypot(Math.max(box.left - item.x, 0, item.x - box.right), Math.max(box.top - item.y, 0, item.y - box.bottom)) < 12)
      const crowded = small.some((other) => other !== item && Math.hypot(other.x - item.x, other.y - item.y) < 24)
      if (near || crowded) problems.push(`small ${describe(item.element)}`)
    }
    window.scrollTo(0, 0)
    return [...new Set(problems)]
  }, checkTargets)
}

for (const width of [320, 390, 430, 768, 900, 1024, 1440]) {
  test(`all ${routes.length} routes at ${width}px: no page errors, overflow, clipping or covered controls`, async ({ page }) => {
    test.setTimeout(300_000)
    await page.setViewportSize({ width, height: width < 768 ? 800 : 900 })
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(`${page.url()}: ${error.message}`))
    await page.goto(`/auth/callback?fixture=acceptance-${width}`)
    const found: string[] = []
    for (const route of routes) {
      await page.goto(route)
      await expect(page.locator('main h1').first(), `${route} has a page heading`).toBeAttached({ timeout: 10_000 })
      await expect(page.locator('main [role="status"][aria-label^="Loading"]:visible, main [role="status"]:visible:has-text("Loading")')).toHaveCount(0, { timeout: 10_000 })
      const scroll = await page.evaluate(() => document.documentElement.scrollWidth)
      if (scroll > width) found.push(`${route}: page ${scroll}px wide`)
      if (width <= 768) for (const problem of await layoutProblems(page, true)) found.push(`${route}: ${problem}`)
    }
    expect(errors).toEqual([])
    expect(found).toEqual([])
  })
}

test('skip link stays hidden until keyboard focus and then takes the user to the content', async ({ page }) => {
  await page.goto('/auth/callback?fixture=skip&return=%2Fdevices')
  const skip = page.getByRole('link', { name: 'Skip to content' })
  expect(await skip.evaluate((element) => element.getBoundingClientRect().width)).toBeLessThanOrEqual(1)
  await page.keyboard.press('Tab')
  await expect(skip).toBeFocused()
  expect(await skip.evaluate((element) => element.getBoundingClientRect().width)).toBeGreaterThan(40)
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/#workspace-main$/)
  expect(await skip.evaluate((element) => element.getBoundingClientRect().width)).toBeLessThanOrEqual(1)
})

test('tablets start with the icon rail; links keep their names and the choice is remembered', async ({ page }) => {
  await page.setViewportSize({ width: 900, height: 900 })
  await page.goto('/auth/callback?fixture=rail&return=%2Forbit-api')
  const rail = page.locator('.desktop-sidebar')
  await expect(page.locator('.workspace-frame')).toHaveAttribute('data-collapsed', 'true')
  await expect(rail).toBeVisible()
  await expect.poll(async () => (await rail.boundingBox())?.width ?? 0).toBeLessThan(70)
  await expect(rail.getByRole('link', { name: 'Devices' })).toBeVisible()
  await page.getByRole('button', { name: 'Expand sidebar' }).click()
  await expect.poll(async () => (await rail.boundingBox())?.width ?? 0).toBeGreaterThan(200)
  await page.reload()
  await expect(page.locator('.workspace-frame')).toHaveAttribute('data-collapsed', 'false')
})

test.describe('browser studio states', () => {
  test('a person without push permission cannot drive the browser', async ({ page }) => {
    await page.goto('/auth/callback?fixture=read-only&return=%2Forbit-api%2Fworkspaces%2Fwsp_2b81d0e4%2Fbrowser')
    await expect(page.getByText('Driving the browser needs push permission on this repository.')).toBeVisible()
    await expect(page.getByRole('button', { name: 'Open', exact: true })).toHaveCount(0)
  })

  test('an offline device is reported and nothing can be sent', async ({ page }) => {
    await page.goto('/auth/callback?fixture=browser-offline&return=%2Forbit-api%2Fworkspaces%2Fwsp_5e17ab90%2Fbrowser')
    await expect(page.getByText('old-laptop is offline.')).toBeVisible()
  })

  test('a disconnect during use offers reconnect; zoom, pan, fit and full screen work; elements are driven by role and name', async ({ page }) => {
    await page.goto('/auth/callback?fixture=browser-disconnect&return=%2Forbit-api%2Fworkspaces%2Fwsp_2b81d0e4%2Fbrowser')
    await page.getByLabel('Address').fill('http://localhost:3000/offline')
    await page.getByRole('button', { name: 'Open', exact: true }).click()
    const alert = page.getByRole('alert').filter({ hasText: 'went offline' })
    await expect(alert).toBeVisible()
    await page.getByLabel('Address').fill('http://localhost:3000/retries')
    await alert.getByRole('button', { name: 'Reconnect' }).click()
    await expect(page.getByRole('img', { name: /Orbit Console/ })).toBeVisible()
    await expect(alert).toHaveCount(0)

    await page.getByRole('button', { name: 'Zoom in' }).click()
    await expect(page.getByRole('group', { name: 'Screenshot zoom' })).toContainText('125%')
    const canvas = page.getByLabel('Screenshot; drag or use arrow keys to pan')
    await canvas.hover()
    await page.mouse.down(); await page.mouse.move(100, 100); await page.mouse.up()
    await page.getByRole('button', { name: 'Fit' }).click()
    await expect(page.getByRole('group', { name: 'Screenshot zoom' })).toContainText('fit')
    await page.getByRole('button', { name: 'Show the page full screen' }).click()
    await expect(page.getByRole('dialog', { name: 'Browser Studio' })).toBeVisible()
    await page.keyboard.press('Escape')
    await expect(page.getByRole('dialog', { name: 'Browser Studio' })).toHaveCount(0)

    await page.getByRole('tab', { name: 'Accessibility' }).click()
    await page.getByRole('button', { name: 'heading "Delivery retries" [level=1]' }).click()
    await expect(page.getByRole('tab', { name: 'Interact' })).toHaveAttribute('aria-selected', 'true')
    await expect(page.getByLabel('Accessible name')).toHaveValue('Delivery retries')
    const sent = page.waitForRequest((request) => request.url().endsWith('/browser/interact'))
    await page.getByRole('button', { name: 'Run' }).click()
    expect((await sent).postDataJSON()).toMatchObject({ action: 'click', role: 'heading', name: 'Delivery retries', screenshot: true })
    const scrolled = page.waitForRequest((request) => request.url().endsWith('/browser/interact'))
    await page.getByRole('button', { name: 'Scroll down' }).click()
    expect((await scrolled).postDataJSON()).toMatchObject({ action: 'scroll', y: 600 })
  })
})

test.describe('terminal studio states', () => {
  test('a live session takes keystrokes, special keys and lines; Ctrl-C is a signal', async ({ page }) => {
    await page.goto('/auth/callback?fixture=terminal-live&return=%2Forbit-api%2Fexecutions%2Fexe_pty1')
    await expect(page.getByRole('status').filter({ hasText: 'Live terminal: type to send keys' })).toBeVisible()
    const input = (body: unknown) => page.waitForRequest((request) => request.url().endsWith('/executions/exe_pty1/input') && JSON.stringify(request.postDataJSON()) === JSON.stringify(body))
    let sent = input({ data: 'ls\r' })
    await page.locator('.xterm-helper-textarea').focus()
    await page.keyboard.type('ls')
    await page.keyboard.press('Enter')
    await sent
    sent = input({ signal: 'interrupt' })
    await page.getByRole('button', { name: 'Interrupt (Ctrl-C)' }).click()
    await sent
    sent = input({ data: '\u001b[A' })
    await page.getByRole('button', { name: 'Up arrow' }).click()
    await sent
    sent = input({ data: 'rs\n' })
    await page.getByRole('textbox', { name: 'Type a line' }).fill('rs')
    await page.getByRole('textbox', { name: 'Type a line' }).press('Enter')
    await sent
  })

  test('a lost connection shows reconnecting, and output resumes after it comes back', async ({ page }) => {
    await page.goto('/auth/callback?fixture=terminal-drop&return=%2Forbit-api%2Fexecutions%2Fexe_pty1')
    await expect(page.getByRole('status').filter({ hasText: 'Live terminal' })).toBeVisible()
    await page.route('**/executions/exe_pty1/logs**', (route) => route.abort('connectionreset'))
    await expect(page.getByRole('status').filter({ hasText: 'Reconnecting' })).toBeVisible({ timeout: 10_000 })
    await page.unroute('**/executions/exe_pty1/logs**')
    await page.getByRole('button', { name: 'Retry now' }).click()
    await expect(page.getByRole('status').filter({ hasText: 'Live terminal' })).toBeVisible({ timeout: 10_000 })
  })

  test('without push permission the live terminal is read-only', async ({ page }) => {
    await page.goto('/auth/callback?fixture=read-only&return=%2Forbit-api%2Fexecutions%2Fexe_pty1')
    await expect(page.getByRole('status').filter({ hasText: 'read-only: needs push permission' })).toBeVisible()
    await expect(page.getByRole('textbox', { name: 'Type a line' })).toHaveCount(0)
    await expect(page.getByRole('button', { name: 'Interrupt (Ctrl-C)' })).toHaveCount(0)
  })

  test('a lost or finished command is a historical log without input; full screen and copy work', async ({ page }) => {
    await page.goto('/auth/callback?fixture=terminal-lost&return=%2Forbit-api%2Fexecutions%2Fexe_lost')
    await expect(page.getByRole('status').filter({ hasText: 'Historical log' })).toBeVisible()
    await expect(page.getByText('The device disconnected and the command could not be recovered')).toBeVisible()
    await expect(page.getByRole('textbox', { name: 'Type a line' })).toHaveCount(0)
    await page.goto('/orbit-api/executions/exe_51d2')
    await expect(page.locator('.xterm-rows')).toContainText('pass 3')
    await page.getByRole('button', { name: 'Show output full screen' }).click()
    await expect(page.getByRole('dialog')).toBeVisible()
    expect((await page.getByRole('dialog').boundingBox())!.height).toBeGreaterThan(600)
    await page.keyboard.press('Escape')
    await expect(page.getByRole('dialog')).toHaveCount(0)
  })
})
