import { expect, test } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'

// Visual evidence for the UI modernization review: FULLREPO_UI_SCREENSHOTS=<dir> npx playwright test ui-screenshots
const output = process.env.FULLREPO_UI_SCREENSHOTS
const screens = [
  { name: '1-dashboard', path: '/', ready: 'text=Latest AI checkpoints' },
  { name: '2-repository-overview', path: '/orbit-api', ready: 'text=Tasks & checkpoints' },
  { name: '3-tasks-checkpoints', path: '/orbit-api/tasks', ready: 'text=ORB-131' },
  { name: '4-task-checkpoint-detail', path: '/orbit-api/tasks/ORB-142', ready: 'text=Next action' },
  // Not yet redesigned (Phase B): kept here to show they inherit the shell and tokens without breaking.
  { name: '5-code-explorer-unmigrated', path: '/orbit-api/blob/main/src/dispatch.ts', ready: 'table.code .tok' },
  { name: '6-pull-request-unmigrated', path: '/orbit-api/pulls/17', ready: 'text=Add dispatch retries', indexing: true },
]
const viewports = [
  { label: 'desktop', width: 1440, height: 960 },
  { label: 'tablet', width: 900, height: 1180 },
  { label: 'mobile', width: 390, height: 844 },
]

for (const viewport of viewports) {
  for (const theme of ['light', 'dark'] as const) {
    test(`ui screenshots ${viewport.label} ${theme}`, async ({ browser, baseURL }) => {
      test.skip(!output, 'Set FULLREPO_UI_SCREENSHOTS to capture evidence')
      const context = await browser.newContext({ viewport, colorScheme: theme, reducedMotion: 'reduce', baseURL })
      try {
        const page = await context.newPage()
        await page.goto('/auth/callback?fixture=ui-screenshots')
        const dir = resolve(output!, viewport.label, theme)
        await mkdir(dir, { recursive: true })
        for (const screen of screens) {
          await page.goto(screen.path)
          await expect(page.locator(screen.ready).first()).toBeVisible()
          // The fixture answers the impact graph with 202 (still indexing): that status stays on the pull page.
          if (!('indexing' in screen)) await expect(page.locator('[role="status"]:visible')).toHaveCount(0)
          else await page.waitForLoadState('networkidle')
          await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
          await page.evaluate(() => document.fonts.ready)
          expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width)
          await page.screenshot({ path: resolve(dir, screen.name + '.png'), fullPage: true, animations: 'disabled' })
        }
      } finally {
        await context.close()
      }
    })
  }
}
