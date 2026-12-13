import { expect, test } from '@playwright/test'
import type { Page } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'

// Visual evidence for review: FULLREPO_UI_SCREENSHOTS=<dir> npx playwright test ui-screenshots
// Each capture waits until the page is ready: its content is visible, no loading indicator remains,
// fonts and images are decoded, the page is scrolled to the top and nothing has focus.
const output = process.env.FULLREPO_UI_SCREENSHOTS
const head = 'b'.repeat(40)
const screens: { name: string; path: string; ready: string; act?: (page: Page) => Promise<void>; settles?: boolean }[] = [
  { name: '01-dashboard', path: '/', ready: 'text=Running executions' },
  { name: '02-devices', path: '/devices', ready: 'text=build-linux-01' },
  { name: '03-workspaces', path: '/workspaces', ready: 'text=wsp_7f3a91c2' },
  { name: '04-executions', path: '/executions', ready: 'text=exe_51d2' },
  { name: '05-execution-detail', path: '/orbit-api/executions/exe_51d2', ready: '.xterm-rows:has-text("pass 3")' },
  { name: '06-workspace-detail', path: '/orbit-api/workspaces/wsp_7f3a91c2', ready: 'text=test/retry.test.ts' },
  { name: '07-tasks-account', path: '/tasks', ready: 'text=ORB-131' },
  { name: '08-checkpoints-account', path: '/checkpoints', ready: 'text=ORB-139' },
  { name: '09-downloads', path: '/downloads', ready: 'text=fr-0.4.0-macos-arm64.tar.gz' },
  { name: '10-repository-overview', path: '/orbit-api', ready: 'text=Tasks & checkpoints' },
  { name: '11-tasks-repository', path: '/orbit-api/tasks', ready: 'text=ORB-131' },
  { name: '12-task-checkpoint-detail', path: '/orbit-api/tasks/ORB-142', ready: 'text=Continue in another AI client' },
  { name: '13-code-explorer', path: '/orbit-api/blob/main/src/dispatch.ts', ready: 'table.code .tok' },
  { name: '14-pull-request-files', path: '/orbit-api/pulls/17', ready: 'text=Ready to merge' },
  // The fixture answers the impact graph with 202 (still indexing): that message stays on the overview.
  { name: '15-pull-request-overview', path: '/orbit-api/pulls/17?tab=overview', ready: 'text=Merge pull request', settles: false },
  { name: '16-device-detail', path: '/devices/rnr_mac', ready: 'text=Shared projects' },
  {
    name: '17-browser-studio', path: '/orbit-api/workspaces/wsp_2b81d0e4/browser', ready: 'text=Browser Studio',
    act: async (page) => {
      await page.getByRole('button', { name: 'Open', exact: true }).click()
      await expect(page.getByRole('img', { name: /Orbit Console/ })).toBeVisible()
      await page.getByRole('tab', { name: 'Network' }).click()
      await expect(page.getByRole('cell', { name: '502' })).toBeVisible()
    },
  },
  { name: '18-terminal-session', path: '/orbit-api/executions/exe_pty1', ready: '.xterm-rows:has-text("ready in 412 ms"), .xterm-rows' },
  { name: '19-pull-requests', path: '/orbit-api/pulls', ready: 'text=Add dispatch retries' },
  { name: '20-commits', path: '/orbit-api/commits/main', ready: 'text=Add dispatch retries and typed delivery events' },
  { name: '21-commit-detail', path: `/orbit-api/commit/${head}`, ready: 'text=src/dispatch.ts' },
  { name: '22-compare', path: '/orbit-api/compare/main...feature/dispatch', ready: 'text=src/dispatch.ts' },
  { name: '23-findings', path: '/orbit-api/findings', ready: 'h1:has-text("Findings")' },
  { name: '24-docs', path: '/orbit-api/docs/context', ready: 'h1:has-text("Project context")' },
  { name: '25-automations', path: '/orbit-api/automations', ready: 'h1:has-text("Automations")' },
  { name: '26-settings', path: '/orbit-api/settings/rules', ready: 'text=Require human review' },
]
const viewports = [
  { label: 'desktop', width: 1440, height: 960 },
  { label: 'tablet', width: 768, height: 1024 },
  { label: 'mobile', width: 390, height: 844 },
]
/** Live regions that stay on screen by design (merge readiness, terminal connection). */
const persistent = ':not(.review-bar):not(.terminal-status)'

for (const viewport of viewports) {
  for (const theme of ['light', 'dark'] as const) {
    test(`ui screenshots ${viewport.label} ${theme}`, async ({ browser, baseURL }) => {
      test.skip(!output, 'Set FULLREPO_UI_SCREENSHOTS to capture evidence')
      test.setTimeout(600_000)
      const context = await browser.newContext({ viewport, colorScheme: theme, reducedMotion: 'reduce', baseURL })
      try {
        const page = await context.newPage()
        await page.goto('/auth/callback?fixture=ui-screenshots')
        const dir = resolve(output!, viewport.label, theme)
        await mkdir(dir, { recursive: true })
        for (const screen of screens) {
          await page.goto(screen.path)
          await expect(page.locator(screen.ready).first()).toBeVisible()
          if (screen.act) await screen.act(page)
          if (screen.settles !== false) await expect(page.locator(`[role="status"]:visible${persistent}`)).toHaveCount(0)
          await expect(page.locator('html')).toHaveAttribute('data-theme', theme)
          await page.evaluate(async () => {
            await document.fonts.ready
            // Only rendered images: a lazy image in a hidden part (the desktop sidebar on phones) never loads.
            const shown = [...document.images].filter((image) => image.checkVisibility())
            await Promise.all(shown.map((image) => Promise.race([image.decode().catch(() => undefined), new Promise((done) => setTimeout(done, 2000))])))
            ;(document.activeElement as HTMLElement | null)?.blur()
            window.scrollTo(0, 0)
          })
          await page.waitForTimeout(150)
          expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(viewport.width)
          await page.screenshot({ path: resolve(dir, screen.name + '.png'), fullPage: true, animations: 'disabled' })
        }
      } finally {
        await context.close()
      }
    })
  }
}
