import { expect, test } from '@playwright/test'

// Phase F sweep: every route opens without a page error and fits a phone screen and a tablet.
const head = 'b'.repeat(40)
const routes = [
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

for (const width of [390, 900]) {
  test(`every route fits ${width}px without page errors`, async ({ page }) => {
    test.setTimeout(180_000)
    await page.setViewportSize({ width, height: 900 })
    const errors: string[] = []
    page.on('pageerror', (error) => errors.push(`${page.url()}: ${error.message}`))
    await page.goto(`/auth/callback?fixture=sweep-${width}`)
    const wide: string[] = []
    for (const route of routes) {
      await page.goto(route)
      await expect(page.locator('main h1, main [role="alert"], main .empty-note').first()).toBeVisible({ timeout: 10_000 })
      await page.waitForLoadState('networkidle').catch(() => undefined)
      const scroll = await page.evaluate(() => document.documentElement.scrollWidth)
      if (scroll > width) wide.push(`${route} (${scroll}px)`)
    }
    expect(errors).toEqual([])
    expect(wide).toEqual([])
  })
}
