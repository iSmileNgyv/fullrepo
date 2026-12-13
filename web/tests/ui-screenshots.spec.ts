import { expect, test } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'

// Visual evidence for the UI modernization review: FULLREPO_UI_SCREENSHOTS=<dir> npx playwright test ui-screenshots
const output = process.env.FULLREPO_UI_SCREENSHOTS
const screens = [
  { name: '01-dashboard', path: '/', ready: 'text=Recent development activity' },
  { name: '02-devices', path: '/devices', ready: 'text=build-linux-01' },
  { name: '03-workspaces', path: '/workspaces', ready: 'text=wsp_7f3a91c2' },
  { name: '04-executions', path: '/executions', ready: 'text=exe_51d2' },
  { name: '05-execution-detail', path: '/orbit-api/executions/exe_51d2', ready: 'text=ℹ pass 3' },
  { name: '06-workspace-detail', path: '/orbit-api/workspaces/wsp_7f3a91c2', ready: 'text=test/retry.test.ts' },
  { name: '07-tasks-account', path: '/tasks', ready: 'text=ORB-131' },
  { name: '08-checkpoints-account', path: '/checkpoints', ready: 'text=ORB-139' },
  { name: '09-downloads', path: '/downloads', ready: 'text=fr-0.4.0-macos-arm64.tar.gz' },
  { name: '10-repository-overview', path: '/orbit-api', ready: 'text=Tasks & checkpoints' },
  { name: '11-tasks-repository', path: '/orbit-api/tasks', ready: 'text=ORB-131' },
  { name: '12-task-checkpoint-detail', path: '/orbit-api/tasks/ORB-142', ready: 'text=Continue in another AI client' },
  { name: '13-code-explorer', path: '/orbit-api/blob/main/src/dispatch.ts', ready: 'table.code .tok' },
  { name: '14-pull-request-files', path: '/orbit-api/pulls/17', ready: 'text=Ready to merge' },
  { name: '16-device-detail', path: '/devices/rnr_mac', ready: 'text=Shared projects' },
  { name: '17-browser-studio', path: '/orbit-api/workspaces/wsp_2b81d0e4/browser', ready: 'text=Browser Studio', act: 'open' },
  { name: '18-terminal-session', path: '/orbit-api/executions/exe_pty1', ready: 'text=npm run dev' },
  { name: '15-pull-request-overview', path: '/orbit-api/pulls/17?tab=overview', ready: 'text=Merge pull request', indexing: true },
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
          if ('act' in screen) {
            await page.getByRole('button', { name: 'Open', exact: true }).click()
            await expect(page.getByRole('img', { name: /Orbit Console/ })).toBeVisible()
            await page.getByRole('tab', { name: 'Network' }).click()
            await expect(page.getByRole('cell', { name: '502' })).toBeVisible()
          }
          // The fixture answers the impact graph with 202 (still indexing): that status stays on the pull page.
          if (!('indexing' in screen)) await expect(page.locator('[role="status"]:visible:not(.review-bar)')).toHaveCount(0)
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
