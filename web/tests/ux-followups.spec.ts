import { expect, test } from '@playwright/test'

// Follow-ups from the visual review: device detail, readable names, full-screen log, terminal input,
// pull request tabs on phones, component versions on Downloads.

test('device detail shows shared projects with their capabilities and changes repositories', async ({ page }) => {
  await page.goto('/auth/callback?fixture=device-detail&return=%2Fdevices')
  await page.getByRole('link', { name: /sam-macbook/ }).click()
  await expect(page).toHaveURL('/devices/rnr_mac')
  await expect(page.getByRole('heading', { name: 'sam-macbook' })).toBeVisible()
  const projects = page.getByRole('table')
  await expect(projects.getByRole('row', { name: /orbit/ }).getByTitle('Terminal (PTY): allowed')).toBeVisible()
  await expect(projects.getByRole('row', { name: /notes/ }).getByTitle('Run commands: not allowed')).toBeVisible()
  await expect(page.getByText('Workspaces on this device')).toBeVisible()
  await page.getByRole('button', { name: 'Change' }).click()
  await page.getByRole('checkbox', { name: /Orbit SDK/ }).check()
  await page.getByRole('button', { name: 'Save' }).click()
  await expect(page.getByText('Repositories saved')).toBeVisible()
})

test('workspace lists lead with project, branch and repository names, not identifiers', async ({ page }) => {
  await page.goto('/auth/callback?fixture=names&return=%2Fworkspaces')
  const first = page.getByRole('row').nth(1)
  await expect(first.getByRole('link').first()).toContainText('ai/ORB-142')
  await expect(first).toContainText('Orbit API')
})

test('execution log opens full screen, closes with Escape, and a terminal session takes input', async ({ page }) => {
  await page.goto('/auth/callback?fixture=log&return=%2Forbit-api%2Fexecutions%2Fexe_51d2')
  await expect(page.getByText('ℹ pass 3')).toBeVisible()
  await page.getByRole('button', { name: 'Show output full screen' }).click()
  const dialog = page.getByRole('dialog')
  await expect(dialog).toBeVisible()
  const box = await dialog.boundingBox()
  expect(box?.height).toBeGreaterThan(700)
  await page.keyboard.press('Escape')
  await expect(page.getByRole('dialog')).toHaveCount(0)

  await page.goto('/orbit-api/executions/exe_pty1')
  const input = page.getByRole('textbox', { name: 'Terminal input' })
  await input.fill('rs')
  const sent = page.waitForRequest((request) => request.url().endsWith('/executions/exe_pty1/input') && request.method() === 'POST')
  await input.press('Enter')
  expect((await sent).postDataJSON()).toEqual({ data: 'rs\n' })
  await expect(input).toHaveValue('')
  await page.getByRole('button', { name: 'On device' }).click()
  await page.getByRole('button', { name: 'Read from device' }).click()
  await expect(page.getByLabel('Output on the device')).toContainText('ready in 412 ms')
})

test('pull request tabs scroll sideways on a phone without widening the page', async ({ page }) => {
  await page.setViewportSize({ width: 390, height: 844 })
  await page.goto('/auth/callback?fixture=tabs-mobile&return=%2Forbit-api%2Fpulls%2F17')
  const tabs = page.getByRole('tablist', { name: 'Pull request sections' })
  await expect(tabs).toBeVisible()
  const sizes = await tabs.evaluate((element) => ({ scroll: element.scrollWidth, client: element.clientWidth, overflow: getComputedStyle(element).overflowX }))
  expect(sizes.overflow).toBe('auto')
  expect(sizes.scroll).toBeGreaterThan(sizes.client)
  const findings = tabs.getByRole('tab', { name: 'Findings' })
  await findings.focus()
  await page.keyboard.press('Enter')
  await expect(page).toHaveURL(/tab=findings/)
  await expect(findings).toBeInViewport()
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBe(390)
})

test('downloads tell server, CLI, native agent and extension versions apart', async ({ page }) => {
  await page.goto('/auth/callback?fixture=downloads&return=%2Fdownloads')
  const versions = page.getByLabel('Versions')
  for (const label of ['Server (this one)', 'fr CLI', 'Native agent', 'VS Code extension']) await expect(versions.getByText(label, { exact: true })).toBeVisible()
  await expect(versions).toContainText('Inside fr for macOS, Linux')
  await expect(page.getByRole('heading', { name: /fr CLI and native agent/ }).first()).toBeVisible()
  await expect(page.getByText('includes native agent').first()).toBeVisible()
})
