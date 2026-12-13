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
  await expect(page.getByRole('alert').filter({ hasText: 'This address is not allowed' })).toBeVisible()
})

test('sandbox workspaces explain that they have no browser', async ({ page }) => {
  await page.goto('/auth/callback?fixture=browser-sandbox&return=%2Forbit-api%2Fworkspaces%2Fwsp_7f3a91c2%2Fbrowser')
  await expect(page.getByText('Only native sessions on a connected device have a browser')).toBeVisible()
})

test('workspace files can be browsed and the workspace ended after confirming', async ({ page }) => {
  await page.goto('/auth/callback?fixture=workspace-files&return=%2Forbit-api%2Fworkspaces%2Fwsp_7f3a91c2')
  const entries = page.getByRole('list', { name: 'Entries' })
  await entries.getByRole('button', { name: 'src' }).click()
  await entries.getByRole('button', { name: /dispatch\.ts/ }).click()
  await expect(page.getByLabel('Contents of src/dispatch.ts')).toContainText('export function dispatchEvent')
  await page.getByRole('button', { name: 'root' }).click()
  await expect(entries.getByRole('button', { name: /package\.json/ })).toBeVisible()
  await page.getByRole('button', { name: 'End workspace' }).click()
  await page.getByRole('dialog').getByRole('button', { name: 'End workspace' }).click()
  await expect(page.getByText('The workspace is being removed')).toBeVisible()
})

test('a device can be added with a one-time token and both setup commands', async ({ page }) => {
  await page.goto('/auth/callback?fixture=add-device&return=%2Fdevices')
  await page.getByRole('button', { name: 'Add device' }).click()
  const dialog = page.getByRole('dialog')
  await dialog.getByLabel('Device name').fill('build-linux-02')
  await dialog.getByRole('checkbox', { name: /Orbit API/ }).check()
  await dialog.getByRole('button', { name: 'Create token' }).click()
  await expect(dialog).toContainText('FULLREPO_ENROLL_TOKEN=fre_synthetic-enrollment-token fr agent setup')
  await expect(dialog).toContainText('fullrepo-runner enroll --hub')
  await dialog.getByRole('button', { name: 'Done' }).click()
  await expect(dialog).toHaveCount(0)
})
