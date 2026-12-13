import { expect, test } from '@playwright/test'

// Regression for React error #31 in 0.5.0: the runner list answers `host` as an object
// ({"os":"macos","arch":"aarch64"}, fullrepo-server runners.rs), not a string.
const productionRunner = {
  id: 'rnr_0JWRN790J6TEEXB8MWMEW2W7A6', name: 'Ismayil MacBook Air (S3.1 test)', status: 'online',
  host: { os: 'macos', arch: 'aarch64' }, version: '0.3.0', createdAt: '2026-12-12T10:00:00Z', lastSeenAt: '2026-12-13T18:15:24Z',
  connected: true, isolation: {}, profiles: ['native'], kind: 'native',
  projects: [{ name: 's4-browser-demo', repository: 'native-agent-test', write: true, exec: true, pty: true, browser: true }],
  keyRotatedAt: null, pausedAt: null, repositories: ['orbit-api'],
}
const partial = { ...productionRunner, id: 'rnr_partial', name: 'no-arch', host: { os: 'linux' }, connected: false, status: 'offline' }
const unknown = { ...productionRunner, id: 'rnr_nohost', name: 'no-host', host: null, connected: false, status: 'offline' }

test('runner host objects render as "macOS · arm64" on the dashboard, devices and device pages', async ({ page }) => {
  const errors: string[] = []
  page.on('pageerror', (error) => errors.push(error.message))
  await page.route('**/api/runners', (route) => route.fulfill({ json: { runners: [productionRunner, partial, unknown] } }))
  await page.goto('/auth/callback?fixture=host-shape')
  await page.goto('/')
  await expect(page.getByText('macOS · arm64').first()).toBeVisible()
  await page.goto('/devices')
  await expect(page.getByRole('row', { name: /Ismayil MacBook Air/ })).toContainText('macOS · arm64')
  await expect(page.getByRole('row', { name: /no-arch/ })).toContainText('Linux')
  await expect(page.getByRole('row', { name: /no-host/ })).toContainText('rnr_nohost')
  await page.getByLabel('Search devices').fill('macos')
  await expect(page.getByRole('row', { name: /Ismayil MacBook Air/ })).toBeVisible()
  await expect(page.getByRole('row', { name: /no-host/ })).toHaveCount(0)
  await page.goto(`/devices/${productionRunner.id}`)
  await expect(page.getByRole('heading', { name: productionRunner.name })).toBeVisible()
  await expect(page.locator('main')).toContainText('macOS · arm64')
  expect(errors).toEqual([])
})
