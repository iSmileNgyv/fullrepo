import { expect, test } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'

const output = process.env.FULLREPO_WORKBENCH_SCREENSHOTS
const screens = [
  { name: 'repositories', path: '/', ready: '.catalog-row' },
  { name: 'overview', path: '/orbit-api', ready: '.overview-ai-link' },
  { name: 'source', path: '/orbit-api/blob/feature/dispatch/src/dispatch.ts', ready: 'table.code .tok' },
]

for (const viewport of [{ width: 1440, height: 960 }, { width: 390, height: 844 }]) {
  for (const theme of ['light', 'dark'] as const) {
    test(`workbench screenshots ${viewport.width}px ${theme}`, async ({ browser, baseURL }) => {
      test.skip(!output, 'Set FULLREPO_WORKBENCH_SCREENSHOTS to capture evidence')
      const context = await browser.newContext({ viewport, colorScheme: theme, reducedMotion: 'reduce', baseURL })
      try {
        const page = await context.newPage()
        await page.goto('/auth/callback?fixture=workbench-screenshots')
        const dir = resolve(output!, viewport.width === 390 ? 'mobile' : 'desktop', theme)
        await mkdir(dir, { recursive: true })
        for (const screen of screens) {
          await page.goto(screen.path)
          await expect(page.locator(screen.ready).first()).toBeVisible()
          if (screen.name === 'overview') await expect(page.locator('.md')).toContainText('Orbit API receives, validates, and dispatches platform events.')
          if (screen.name === 'source') await expect(page.getByTitle('function dispatchEvent, line 7')).toBeVisible()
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
