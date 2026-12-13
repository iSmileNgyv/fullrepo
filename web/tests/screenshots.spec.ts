import { expect, test } from '@playwright/test'
import { mkdir } from 'node:fs/promises'
import { resolve } from 'node:path'

const output = process.env.FULLREPO_SCREENSHOTS
const baseline = process.env.FULLREPO_BASELINE_WEB
const pages = [
  ['login', '/login', 'Sign in with ISO'],
  ['repositories', '/', 'Orbit API'],
  ['source', '/orbit-api', 'Orbit API receives, validates, and dispatches platform events.'],
  ['file', '/orbit-api/blob/feature/dispatch/src/dispatch.ts', 'attempts: number'],
  ['pull-request', '/orbit-api/pulls/17', 'Add dispatch retries #17'],
  ['rules', '/orbit-api/settings/rules', 'Require human review'],
  ['connect', '/connect', 'MCP URL'],
] as const

for (const view of [{ name: 'desktop', width: 1440, height: 960 }, { name: 'mobile', width: 390, height: 844 }]) {
  for (const theme of ['light', 'dark'] as const) {
    test(`screenshots ${view.name} ${theme}`, async ({ browser }) => {
      test.skip(!output, 'Set FULLREPO_SCREENSHOTS to capture evidence')
      test.setTimeout(90_000)
      const context = await browser.newContext({ viewport: view, colorScheme: theme, reducedMotion: 'reduce' })
      const page = await context.newPage()
      const stages = [
        { label: 'after', origin: 'http://127.0.0.1:5173' },
        ...(baseline ? [{ label: 'before', origin: 'http://127.0.0.1:5175' }] : []),
      ]
      for (const { label, origin } of stages) {
        const dir = resolve(output!, label, view.name, theme)
        await mkdir(dir, { recursive: true })
        await page.goto(`${origin}/auth/callback?fixture=capture`)
        for (const [name, path, ready] of pages) {
          await page.goto(origin + path)
          await expect(page.getByText(ready, { exact: false }).first()).toBeVisible()
          if (name === 'file') await expect(page.locator('table.code .tok').first()).toBeVisible()
          if (name === 'pull-request') {
            await expect(page.getByText('Adds retry handling and preserves the original delivery ID.')).toBeVisible()
            await expect(page.getByRole('button', { name: 'src/dispatch.ts', exact: true })).toBeVisible()
          }
          await page.evaluate(() => document.fonts.ready)
          if (label === 'after') expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(view.width)
          await page.screenshot({ path: resolve(dir, `${name}.png`), animations: 'disabled', fullPage: true })
        }
      }
      await context.close()
    })
  }
}
