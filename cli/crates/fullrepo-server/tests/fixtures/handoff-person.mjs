// The person at the device in the browser handoff tests (tests/native.rs): connects to the visible
// window the agent opened (tests only: FULLREPO_AGENT_BROWSER_TEST_DEBUG_PORT) and does what a person
// would there. Prints one JSON line with what it saw.
//   node handoff-person.mjs <debug port> <action> [blocked url]
// Actions: signin-resume (sign in, try a blocked origin, close and get back the control tab, Resume
// AI), cancel (press Cancel), close-window (close the whole window), look (report only).
import { createRequire } from 'node:module';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';

const [port, action, blockedUrl] = process.argv.slice(2);
const modules = process.env.FULLREPO_AGENT_BROWSER_DIR;
const resolved = createRequire(join(modules, 'package.json')).resolve('playwright');
const loaded = await import(pathToFileURL(resolved).href);
const { chromium } = loaded.chromium ? loaded : loaded.default;
const CONTROL = 'http://fullrepo-handoff.localhost/';
const SIGN_IN = { user: 'ada', password: 'person-password-8' };

let browser;
for (let attempt = 0; !browser; attempt++) {
  try {
    browser = await chromium.connectOverCDP(`http://127.0.0.1:${port}`);
  } catch (error) {
    if (attempt > 50) throw error;
    await new Promise((resolve) => setTimeout(resolve, 200));
  }
}
const context = browser.contexts()[0];
const pages = async (wanted) => {
  for (let attempt = 0; attempt < 100; attempt++) {
    const found = context.pages().filter(wanted);
    if (found.length) return found;
    await new Promise((resolve) => setTimeout(resolve, 100));
  }
  throw new Error('page not found');
};
const control = async () => {
  const [page] = await pages((page) => page.url().startsWith(CONTROL));
  await page.getByRole('button', { name: 'Resume AI' }).waitFor();
  return page;
};
const [app] = await pages((page) => !page.url().startsWith(CONTROL) && page.url() !== 'about:blank');
const seen = { headless: false, control: await (await control()).innerText('body'), app: app.url() };

if (action === 'signin-resume') {
  await app.waitForURL(/\/signin/);
  await app.getByLabel('Username').fill(SIGN_IN.user);
  await app.getByLabel('Password').fill(SIGN_IN.password);
  await app.getByRole('button', { name: 'Sign in' }).click();
  await app.waitForURL(/\/callback\?code=/);
  await app.getByText('Welcome back').waitFor();
  // The network boundary holds for the person too.
  if (blockedUrl) {
    const other = await context.newPage();
    seen.blocked = await other.goto(blockedUrl, { timeout: 5000 }).then(() => 'opened', (error) => error.message.split('\n')[0]);
    await other.close();
  }
  // A closed control tab comes back.
  const first = await control();
  await first.close();
  await new Promise((resolve) => setTimeout(resolve, 1200));
  const again = await control();
  seen.controlReopened = again !== first;
  // Pages cannot reach the control tab's address.
  seen.forged = await app.evaluate(async (url) => {
    try {
      const answer = await fetch(url, { method: 'POST' });
      return `status ${answer.status}`;
    } catch (error) {
      return `failed: ${error.message}`;
    }
  }, `${again.url()}/resume`);
  await new Promise((resolve) => setTimeout(resolve, 800));
  seen.stillOpen = !again.isClosed() && (await again.getByRole('button', { name: 'Resume AI' }).isEnabled());
  seen.lastUrl = app.url();
  await again.getByRole('button', { name: 'Resume AI' }).click();
  await again.getByText('Handing the browser back').waitFor();
} else if (action === 'cancel') {
  const page = await control();
  await page.getByRole('button', { name: 'Cancel' }).click();
  await page.getByText('Cancelled').waitFor();
} else if (action === 'close-window') {
  const session = await browser.newBrowserCDPSession();
  await session.send('Browser.close').catch(() => {});
}
console.log(JSON.stringify(seen));
process.exit(0);
