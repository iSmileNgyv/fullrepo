import { expect, test } from '@playwright/test'

// Phase B: the pull request layout and the code explorer keep every action reachable.

test('pull request: review bar, tabs with deep links, overview with checks and merge, diff by default', async ({ page }) => {
  await page.goto('/auth/callback?fixture=phase-b-pull&return=%2Forbit-api%2Fpulls%2F17')
  await expect(page.getByRole('heading', { name: 'Add dispatch retries #17' })).toBeVisible()
  await expect(page.getByRole('status', { name: 'Merge readiness' })).toContainText('Ready to merge')
  await expect(page.getByRole('tab', { name: 'Files changed' })).toHaveAttribute('aria-selected', 'true')
  await expect(page.getByRole('button', { name: 'src/dispatch.ts', exact: true })).toBeVisible()
  await page.getByRole('button', { name: 'Review and merge' }).click()
  await expect(page).toHaveURL(/tab=overview/)
  await expect(page.getByRole('button', { name: 'Approve', exact: true })).toBeVisible()
  await expect(page.getByRole('button', { name: 'Merge pull request' })).toBeVisible()
  await expect(page.getByText('Adds retry handling and preserves the original delivery ID.')).toBeVisible()
  await page.reload()
  await expect(page.getByRole('tab', { name: 'Overview' })).toHaveAttribute('aria-selected', 'true')
  await page.getByRole('tab', { name: 'Merge analysis' }).click()
  await expect(page).toHaveURL(/tab=merge/)
  await page.getByRole('button', { name: 'Edit' }).click()
  await expect(page.getByRole('button', { name: 'Cancel' })).toBeVisible()
})

test('code explorer: go to file finds files in closed folders and opens them', async ({ page }) => {
  await page.goto('/auth/callback?fixture=phase-b-explorer&return=%2Forbit-api%2Ftree%2Fmain')
  const explorer = page.getByRole('navigation', { name: 'File explorer' })
  await explorer.getByLabel('Go to file').fill('dispatch')
  await explorer.getByRole('region', { name: 'Matching files' }).getByRole('link', { name: /dispatch\.ts/ }).click()
  await expect(page).toHaveURL('/orbit-api/blob/main/src/dispatch.ts')
  await expect(page.getByRole('heading', { name: 'dispatch.ts' })).toBeVisible()
  await expect(explorer.getByLabel('Go to file')).toHaveValue('')
})
