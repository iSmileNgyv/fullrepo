import { expect, test } from '@playwright/test'

// Phase D: Browser Studio drives a native session's browser through the existing operations.

test('browser studio opens a page, shows the screenshot and diagnostics, and reports refused origins', async ({ page }) => {
  await page.goto('/auth/callback?fixture=browser-studio&return=%2Forbit-api%2Fworkspaces%2Fwsp_2b81d0e4')
  await page.getByRole('link', { name: 'Browser Studio' }).click()
  await expect(page.getByRole('heading', { name: 'Browser Studio' })).toBeVisible()
  await page.getByRole('button', { name: 'Open', exact: true }).click()
  await expect(page.getByRole('img', { name: /Orbit Console/ })).toBeVisible()
  await expect(page.getByText('HTTP 200')).toBeVisible()
  await page.getByRole('tab', { name: 'Console' }).click()
  await expect(page.getByText(/502 \(Bad Gateway\)/)).toBeVisible()
  await page.getByRole('tab', { name: 'Network' }).click()
  await expect(page.getByRole('cell', { name: '502' })).toBeVisible()
  await page.getByRole('tab', { name: 'Accessibility' }).click()
  await expect(page.getByText('heading "Delivery retries"')).toBeVisible()
  await page.getByLabel('Address').fill('https://example.com/')
  await page.getByRole('button', { name: 'Open', exact: true }).click()
  await expect(page.getByRole('alert').filter({ hasText: 'Only loopback addresses' })).toBeVisible()
})

test('sandbox workspaces explain that they have no browser', async ({ page }) => {
  await page.goto('/auth/callback?fixture=browser-sandbox&return=%2Forbit-api%2Fworkspaces%2Fwsp_7f3a91c2%2Fbrowser')
  await expect(page.getByText('Only native sessions on a connected device have a browser')).toBeVisible()
})
