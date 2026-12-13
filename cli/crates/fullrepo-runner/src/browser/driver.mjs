// FullRepo browser driver (S4). Started by `fr agent` for one native session, one JSON request per
// line on stdin, one JSON answer per line on stdout. It drives Playwright's Chromium in a profile
// of its own per project (never the person's browser profile) and keeps what it observes
// (console, network, screenshots) on this device; only bounded answers leave it.
//
// Requests: {"id":1,"op":"navigate",...}; answers: {"id":1,"ok":true,"result":{...}} or
// {"id":1,"ok":false,"code":"...","message":"..."}. The first request is "init".

import { createInterface } from 'node:readline';
import { createServer, request as httpRequest } from 'node:http';
import { connect } from 'node:net';
import { existsSync, mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { createRequire } from 'node:module';
import { pathToFileURL } from 'node:url';

const MAX_ENTRIES = 1000;
const MAX_BODIES = 200;
const MAX_TEXT = 2000;
const FULL_PAGE_MAX_HEIGHT = 8000;
const NAV_TIMEOUT = 15000;
const ACTION_TIMEOUT = 8000;

class Refusal extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

let settings = null;
let playwright = null;
let context = null;
let page = null;
let mode = null; // the viewport the context was created with
let engine = 'chromium'; // the engine of the open context, or the next one
const ENGINES = ['chromium', 'firefox', 'webkit'];
let shots = 0;
const consoleLog = [];
const network = [];
const bodies = new Map(); // seq -> Response, the most recent MAX_BODIES
let seq = 0;
const watched = new WeakSet();

const PRESETS = {
  desktop: { width: 1280, height: 800, deviceScaleFactor: 1, isMobile: false, hasTouch: false },
  tablet: { width: 820, height: 1180, deviceScaleFactor: 2, isMobile: true, hasTouch: true },
  mobile: { width: 390, height: 844, deviceScaleFactor: 3, isMobile: true, hasTouch: true },
};
const MOBILE_AGENT =
  'Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Mobile Safari/537.36';

function viewportOf(text) {
  if (!text) return null;
  if (PRESETS[text]) return { name: text, ...PRESETS[text] };
  const match = /^(\d{3,4})x(\d{3,4})$/.exec(text);
  if (!match) throw new Refusal('invalid_input', 'viewport: desktop, tablet, mobile or WIDTHxHEIGHT');
  const width = Number(match[1]);
  const height = Number(match[2]);
  if (width < 240 || width > 3840 || height < 240 || height > 4000) {
    throw new Refusal('invalid_input', 'viewport: 240 to 3840 wide, 240 to 4000 high');
  }
  return { name: text, width, height, deviceScaleFactor: 1, isMobile: false, hasTouch: false };
}

// ------------------------------------------------------------------ origins

const LOOPBACK = (host) =>
  host === 'localhost' ||
  host.endsWith('.localhost') ||
  host === '[::1]' ||
  /^127\.\d{1,3}\.\d{1,3}\.\d{1,3}$/.test(host);

/** Loopback always; other origins only when the device's owner listed them (or `*`). */
export function allowedUrl(text, origins) {
  let url;
  try {
    url = new URL(text);
  } catch {
    return false;
  }
  if (url.href === 'about:blank') return true;
  // A WebSocket belongs to the origin of the same host and port.
  if (url.protocol === 'ws:' || url.protocol === 'wss:') {
    return allowedUrl(text.replace(/^ws/i, 'http'), origins);
  }
  if (url.protocol !== 'http:' && url.protocol !== 'https:') return false;
  if (LOOPBACK(url.hostname)) return true;
  return origins.some((origin) => origin === '*' || origin === url.origin);
}

// ------------------------------------------------------------------ redaction

const SECRET_HEADER = /^(authorization|proxy-authorization|cookie|set-cookie)$|token|secret|password|passwd|api[-_]?key|session|csrf|xsrf|auth/i;
const SECRET_PARAM = /token|secret|password|passwd|api[-_]?key|session|auth|code|sig|signature|credential/i;

export function redactUrl(text) {
  try {
    const url = new URL(text);
    if (url.username || url.password) {
      url.username = url.username ? 'redacted' : '';
      url.password = url.password ? 'redacted' : '';
    }
    for (const key of [...url.searchParams.keys()]) {
      if (SECRET_PARAM.test(key)) url.searchParams.set(key, 'redacted');
    }
    return clip(url.href, MAX_TEXT);
  } catch {
    return clip(text, MAX_TEXT);
  }
}

export function redactHeaders(headers) {
  const out = {};
  for (const [name, value] of Object.entries(headers || {})) {
    out[name] = SECRET_HEADER.test(name) ? '[redacted]' : clip(String(value), 500);
  }
  return out;
}

function clip(text, limit) {
  text = String(text ?? '');
  return text.length > limit ? `${text.slice(0, limit)}… (${text.length} characters)` : text;
}

// ------------------------------------------------------------------ browser

function remember(list, entry) {
  list.push(entry);
  if (list.length > MAX_ENTRIES) list.splice(0, list.length - MAX_ENTRIES);
}

function watch(target) {
  target.on('console', (message) => {
    const location = message.location();
    remember(consoleLog, {
      seq: ++seq,
      at: new Date().toISOString(),
      level: message.type(),
      text: clip(message.text(), MAX_TEXT),
      source: location?.url ? `${redactUrl(location.url)}:${location.lineNumber + 1}` : undefined,
    });
  });
  target.on('pageerror', (error) => {
    remember(consoleLog, {
      seq: ++seq,
      at: new Date().toISOString(),
      level: 'pageerror',
      text: clip(error.stack || String(error), MAX_TEXT),
    });
  });
}

function track(target) {
  const entries = new WeakMap();
  target.on('request', (request) => {
    const entry = {
      seq: ++seq,
      at: new Date().toISOString(),
      method: request.method(),
      url: redactUrl(request.url()),
      type: request.resourceType(),
      navigation: request.isNavigationRequest() || undefined,
      started: Date.now(),
      request,
    };
    entries.set(request, entry);
    remember(network, entry);
  });
  target.on('response', (response) => {
    const entry = entries.get(response.request());
    if (!entry) return;
    entry.status = response.status();
    entry.mimeType = (response.headers()['content-type'] || '').split(';')[0] || undefined;
    entry.ms = Date.now() - entry.started;
    entry.response = response;
    bodies.set(entry.seq, response);
    if (bodies.size > MAX_BODIES) bodies.delete(bodies.keys().next().value);
  });
  target.on('requestfailed', (request) => {
    const entry = entries.get(request);
    if (!entry) return;
    entry.failure = clip(request.failure()?.errorText || 'failed', 300);
    entry.ms = Date.now() - entry.started;
  });
}

async function open(viewport, wantedEngine) {
  const wanted = viewport || mode || { name: 'desktop', ...PRESETS.desktop };
  if (wantedEngine && !ENGINES.includes(wantedEngine)) {
    throw new Refusal('invalid_input', 'engine: chromium, firefox or webkit');
  }
  if (context && wantedEngine && wantedEngine !== engine) {
    // Another engine: the same page in a browser of that engine, with its own profile.
    const url = page.url();
    await context.close().catch(() => {});
    context = null;
    engine = wantedEngine;
    mode = wanted;
    await launch();
    if (url && url !== 'about:blank') await page.goto(url, { timeout: NAV_TIMEOUT }).catch(() => {});
    return;
  }
  if (wantedEngine) engine = wantedEngine;
  if (context) {
    const sameKind =
      mode.isMobile === wanted.isMobile &&
      mode.deviceScaleFactor === wanted.deviceScaleFactor &&
      mode.hasTouch === wanted.hasTouch;
    if (sameKind) {
      if (mode.width !== wanted.width || mode.height !== wanted.height) {
        await page.setViewportSize({ width: wanted.width, height: wanted.height });
      }
      mode = wanted;
      return;
    }
    // Mobile emulation is fixed when a context is created: reopen the same profile, same page.
    const url = page.url();
    await context.close().catch(() => {});
    context = null;
    mode = wanted;
    await launch();
    if (url && url !== 'about:blank') await page.goto(url, { timeout: NAV_TIMEOUT }).catch(() => {});
    return;
  }
  mode = wanted;
  await launch();
}

// ------------------------------------------------------------------ network boundary

// Chromium sends everything that is not loopback through this proxy, which lets through only the
// origins the device's owner listed. Unlike request routing, it also sees every redirect hop,
// WebSocket and connection a page makes, so nothing else leaves the browser.
let proxy = null;

function allowedHost(host, port, scheme) {
  const origins = settings.origins;
  // Some engines send loopback through the proxy too.
  if (origins.includes('*') || LOOPBACK(host.toLowerCase())) return true;
  const candidates = scheme ? [scheme] : ['https', 'http'];
  return candidates.some((name) => {
    const standard = (name === 'https' && port === 443) || (name === 'http' && port === 80);
    return origins.includes(`${name}://${host}${standard ? '' : `:${port}`}`);
  });
}

function startProxy() {
  if (proxy) return proxy;
  const server = createServer((request, response) => {
    // Plain HTTP through the proxy: an absolute URL.
    let url;
    try {
      url = new URL(request.url);
    } catch {
      response.writeHead(400).end();
      return;
    }
    const port = Number(url.port) || 80;
    if (url.protocol !== 'http:' || !allowedHost(url.hostname, port, 'http')) {
      block('Connection', url.href);
      response.writeHead(403, { 'Content-Type': 'text/plain' }).end('Blocked by FullRepo: not an allowed origin');
      return;
    }
    const upstream = httpRequest(
      { host: url.hostname, port, method: request.method, path: `${url.pathname}${url.search}`, headers: request.headers },
      (answer) => {
        response.writeHead(answer.statusCode, answer.headers);
        answer.pipe(response);
      },
    );
    upstream.on('error', () => response.destroy());
    request.pipe(upstream);
  });
  // HTTPS, WSS and WS: a tunnel to host:port.
  server.on('connect', (request, client, head) => {
    const [host, portText] = request.url.split(/:(?=\d+$)/);
    const port = Number(portText) || 443;
    const name = host.replace(/^\[|\]$/g, '');
    if (!allowedHost(host, port, port === 443 ? 'https' : null)) {
      block('Connection', `${port === 443 ? 'https' : 'http'}://${host}:${port}/`);
      client.end('HTTP/1.1 403 Forbidden\r\n\r\n');
      return;
    }
    const upstream = connect(port, name, () => {
      client.write('HTTP/1.1 200 Connection Established\r\n\r\n');
      if (head?.length) upstream.write(head);
      upstream.pipe(client);
      client.pipe(upstream);
    });
    upstream.on('error', () => client.destroy());
    client.on('error', () => upstream.destroy());
  });
  // WebSocket as a plain HTTP upgrade (WebKit sends ws:// this way): passed on as it came.
  server.on('upgrade', (request, client, head) => {
    let url;
    try {
      url = new URL(request.url);
    } catch {
      client.end('HTTP/1.1 400 Bad Request\r\n\r\n');
      return;
    }
    const port = Number(url.port) || 80;
    // WebKit writes the WebSocket's own URL (ws://...), others an http:// one.
    if (!['http:', 'ws:'].includes(url.protocol) || !allowedHost(url.hostname, port, 'http')) {
      block('WebSocket', url.href.replace(/^http/, 'ws'));
      client.end('HTTP/1.1 403 Forbidden\r\n\r\n');
      return;
    }
    const upstream = connect(port, url.hostname.replace(/^\[|\]$/g, ''), () => {
      const headers = [];
      for (let i = 0; i < request.rawHeaders.length; i += 2) {
        if (!/^proxy-/i.test(request.rawHeaders[i])) headers.push(`${request.rawHeaders[i]}: ${request.rawHeaders[i + 1]}`);
      }
      upstream.write(`${request.method} ${url.pathname}${url.search} HTTP/1.1\r\n${headers.join('\r\n')}\r\n\r\n`);
      if (head?.length) upstream.write(head);
      upstream.pipe(client);
      client.pipe(upstream);
    });
    upstream.on('error', () => client.destroy());
    client.on('error', () => upstream.destroy());
  });
  proxy = new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(`http://127.0.0.1:${server.address().port}`));
  });
  return proxy;
}

async function launch() {
  const profileDir = join(settings.profileDir, engine);
  mkdirSync(profileDir, { recursive: true, mode: 0o700 });
  const type = playwright[engine];
  if (!existsSync(type.executablePath())) {
    throw new Refusal(
      'browser_not_installed',
      `${engine} is not installed on the device: its owner runs fr agent browser install --engine ${engine}`,
    );
  }
  // Any origin allowed: nothing to guard at the network level.
  const network = settings.origins.includes('*') ? {} : { proxy: { server: await startProxy() } };
  try {
    context = await type.launchPersistentContext(profileDir, {
      headless: settings.headless,
      viewport: { width: mode.width, height: mode.height },
      deviceScaleFactor: mode.deviceScaleFactor,
      // Firefox has no mobile emulation: phone size, touch and user agent only.
      isMobile: engine === 'firefox' ? undefined : mode.isMobile,
      hasTouch: mode.hasTouch,
      userAgent: mode.isMobile ? MOBILE_AGENT : undefined,
      acceptDownloads: false,
      serviceWorkers: 'block',
      ...network,
      // Tests only: resolve names such as blocked.test to loopback inside this browser.
      args: settings.hostRules && engine === 'chromium' ? [`--host-resolver-rules=${settings.hostRules}`] : [],
      firefoxUserPrefs:
        settings.hostRules && engine === 'firefox'
          ? { 'network.dns.localDomains': settings.hostRules.replace(/^MAP (\S+) .*$/, '$1') }
          : undefined,
    });
  } catch (error) {
    const text = String(error?.message || error);
    if (/Executable doesn't exist|missing dependencies|Host system is missing/i.test(text)) {
      throw new Refusal(
        'browser_not_installed',
        `${engine} cannot start on the device (${clip(text.split('\n')[0], 300)}): its owner runs fr agent browser install --engine ${engine}`,
      );
    }
    if (/Failed to launch the browser process/i.test(text)) {
      const reason = (text.match(/\[err\] (?!\*\*\*)(.*)/) || [])[1] || 'see browser/driver.log on the device';
      throw new Refusal('browser_unavailable', `${engine} could not start on this device: ${clip(reason, 300)}. Use another engine (chromium is the default)`);
    }
    if (/ProcessSingleton|SingletonLock|profile.*in use|already running/i.test(text)) {
      throw new Refusal('browser_busy', 'Another session of this project has its browser open; close it there (browser_close) first');
    }
    throw error;
  }
  context.setDefaultTimeout(ACTION_TIMEOUT);
  context.setDefaultNavigationTimeout(NAV_TIMEOUT);
  // Every request of every page stays within the allowed origins: navigations (also after
  // redirects), subresources, fetches, frames and WebSockets.
  await context.route('**/*', (route) => {
    const request = route.request();
    if (allowedUrl(request.url(), settings.origins)) return route.fallback();
    let navigation = false;
    try {
      navigation = request.isNavigationRequest() && request.frame().parentFrame() === null;
    } catch {}
    block(navigation ? 'Navigation' : `Request (${request.resourceType()})`, request.url());
    return route.abort('blockedbyclient');
  });
  await context.routeWebSocket(/.*/, (socket) => {
    if (allowedUrl(socket.url(), settings.origins)) return socket.connectToServer();
    block('WebSocket', socket.url());
    return socket.close({ code: 1008, reason: 'Blocked by FullRepo: not an allowed origin' });
  });
  context.on('page', adopt);
  for (const existing of context.pages()) adopt(existing);
  page = context.pages()[0] || (await context.newPage());
}

/** Console and network of every page of the context, once each. */
function adopt(opened) {
  if (watched.has(opened)) return;
  watched.add(opened);
  watch(opened);
  track(opened);
  // A second line: should a page ever arrive at another origin, it is left at once.
  opened.on('framenavigated', (frame) => {
    if (frame === opened.mainFrame() && !allowedUrl(frame.url(), settings.origins)) {
      block('Page', frame.url());
      opened.goto('about:blank').catch(() => {});
    }
  });
}

function block(what, url) {
  remember(consoleLog, {
    seq: ++seq,
    at: new Date().toISOString(),
    level: 'blocked',
    text: `${what} to ${redactUrl(url)} blocked: not an allowed origin`,
  });
}

async function current() {
  if (!context) await open(null);
  // A page the app opened (target=_blank) becomes the current one.
  const pages = context.pages();
  if (!pages.includes(page)) page = pages[pages.length - 1] || (await context.newPage());
  return page;
}

async function state(extra = {}) {
  const p = page;
  return {
    url: p ? redactUrl(p.url()) : null,
    title: p ? await p.title().catch(() => '') : null,
    engine: context ? engine : null,
    viewport: mode ? { name: mode.name, width: mode.width, height: mode.height, mobile: mode.isMobile } : null,
    ...extra,
  };
}

/** Console errors and failed requests since `since`, as counts and a few examples. */
function since(mark) {
  const errors = consoleLog.filter((entry) => entry.seq > mark && ['error', 'pageerror', 'blocked'].includes(entry.level));
  const failed = network.filter((entry) => entry.seq > mark && (entry.failure || entry.status >= 400));
  return {
    consoleErrors: errors.length,
    failedRequests: failed.length,
    examples: [
      ...errors.slice(0, 3).map((entry) => `${entry.level}: ${clip(entry.text, 300)}`),
      ...failed.slice(0, 3).map((entry) => `${entry.status || entry.failure} ${entry.method} ${clip(entry.url, 300)}`),
    ],
    cursor: seq,
  };
}

async function settle(p) {
  await p.waitForLoadState('load', { timeout: 5000 }).catch(() => {});
  await p.waitForLoadState('networkidle', { timeout: 1500 }).catch(() => {});
}

// ------------------------------------------------------------------ screenshots

function dimensions(buffer) {
  if (buffer.length > 24 && buffer.readUInt32BE(0) === 0x89504e47) {
    return { width: buffer.readUInt32BE(16), height: buffer.readUInt32BE(20) };
  }
  let offset = 2; // JPEG: find a start-of-frame marker
  while (offset + 9 < buffer.length) {
    if (buffer[offset] !== 0xff) return null;
    const marker = buffer[offset + 1];
    const length = buffer.readUInt16BE(offset + 2);
    if (marker >= 0xc0 && marker <= 0xcf && ![0xc4, 0xc8, 0xcc].includes(marker)) {
      return { height: buffer.readUInt16BE(offset + 5), width: buffer.readUInt16BE(offset + 7) };
    }
    offset += 2 + length;
  }
  return null;
}

async function screenshot(input) {
  const p = await current();
  const options = { scale: 'css', animations: 'disabled', caret: 'hide', timeout: ACTION_TIMEOUT };
  let target = p;
  let truncated = false;
  if (input.selector) {
    target = locate(p, input);
  } else if (input.fullPage) {
    const height = await p.evaluate(() => document.documentElement.scrollHeight).catch(() => 0);
    if (height > FULL_PAGE_MAX_HEIGHT) {
      options.clip = { x: 0, y: 0, width: mode.width, height: FULL_PAGE_MAX_HEIGHT };
      truncated = true;
    }
    options.fullPage = true;
  }
  const png = await target.screenshot({ ...options, type: 'png' });
  mkdirSync(settings.shotsDir, { recursive: true, mode: 0o700 });
  const path = join(settings.shotsDir, `${String(++shots).padStart(4, '0')}-${Date.now()}.png`);
  writeFileSync(path, png, { mode: 0o600 });
  const budget = Math.max(0, Number(input.maxImageBytes) || 0);
  const size = dimensions(png);
  const shot = { path, width: size?.width, height: size?.height, bytes: png.length, truncatedAt: truncated ? FULL_PAGE_MAX_HEIGHT : undefined };
  let image = png.length <= budget && input.format !== 'jpeg' ? { mimeType: 'image/png', buffer: png } : null;
  for (const quality of [85, 70, 55, 40]) {
    if (image || input.format === 'png') break;
    const jpeg = await target.screenshot({ ...options, type: 'jpeg', quality });
    if (jpeg.length <= budget) image = { mimeType: 'image/jpeg', buffer: jpeg, quality };
  }
  if (!image) {
    shot.inline = false;
    shot.note = budget
      ? `Too large to return (budget ${budget} bytes): use selector, a smaller viewport or fullPage=false. Kept on the device.`
      : 'Kept on the device only.';
    return shot;
  }
  shot.inline = true;
  shot.format = image.mimeType;
  shot.quality = image.quality;
  shot.imageBytes = image.buffer.length;
  shot.image = { mimeType: image.mimeType, data: image.buffer.toString('base64') };
  return shot;
}

// ------------------------------------------------------------------ targets

function locate(p, input) {
  let locator;
  if (input.selector) locator = p.locator(input.selector);
  else if (input.role) locator = p.getByRole(input.role, input.name ? { name: input.name, exact: !!input.exact } : {});
  else if (input.label) locator = p.getByLabel(input.label, { exact: !!input.exact });
  else if (input.placeholder) locator = p.getByPlaceholder(input.placeholder, { exact: !!input.exact });
  else if (input.testId) locator = p.getByTestId(input.testId);
  else if (input.text) locator = p.getByText(input.text, { exact: !!input.exact });
  else return null;
  return Number.isInteger(input.index) ? locator.nth(input.index) : locator;
}

function targetOf(p, input) {
  const locator = locate(p, input);
  if (!locator) throw new Refusal('invalid_input', 'Name a target: selector, role (+ name), label, placeholder, testId or text');
  return locator;
}

// ------------------------------------------------------------------ actions

const actions = {
  async init(input) {
    settings = {
      profileDir: input.profileDir,
      shotsDir: input.shotsDir,
      origins: input.origins || [],
      headless: input.headless !== false,
      hostRules: typeof input.hostRules === 'string' ? input.hostRules : null,
    };
    try {
      const resolved = createRequire(join(input.moduleDir, 'package.json')).resolve('playwright');
      const loaded = await import(pathToFileURL(resolved).href);
      playwright = loaded.chromium ? loaded : loaded.default;
    } catch {
      throw new Refusal('browser_not_installed', 'Playwright is not installed for the agent: run fr agent browser install on the device');
    }
    return { playwright: playwright.chromium ? 'ok' : 'missing' };
  },

  async navigate(input) {
    if (input.url && !allowedUrl(input.url, settings.origins)) {
      throw new Refusal(
        'origin_not_allowed',
        'Only loopback addresses (localhost, 127.0.0.1, [::1]) and origins the device owner allowed (fr agent share --browser-origin) can be opened',
      );
    }
    await open(viewportOf(input.viewport), input.engine);
    const p = await current();
    const mark = seq;
    let response = null;
    const waitUntil = input.waitUntil || 'load';
    if (input.url) response = await p.goto(input.url, { waitUntil });
    else if (input.back) response = await p.goBack({ waitUntil });
    else if (input.forward) response = await p.goForward({ waitUntil });
    else if (input.reload || input.viewport || input.engine) response = await p.reload({ waitUntil });
    await settle(p);
    const result = await state({ status: response?.status() ?? null, ...since(mark) });
    if (input.screenshot) result.screenshot = await screenshot({ ...input, selector: undefined });
    return result;
  },

  async screenshot(input) {
    if (input.viewport) await open(viewportOf(input.viewport));
    const p = await current();
    if (input.viewport) await settle(p);
    return { ...(await state()), screenshot: await screenshot(input) };
  },

  async inspect(input) {
    const p = await current();
    const max = Math.min(Number(input.maxBytes) || 32768, 131072);
    const modeName = input.mode || 'aria';
    if (modeName === 'aria') {
      const root = input.selector ? p.locator(input.selector).first() : p.locator('body');
      const text = await root.ariaSnapshot({ timeout: ACTION_TIMEOUT });
      return { ...(await state()), mode: modeName, truncated: text.length > max, text: text.slice(0, max) };
    }
    if (modeName === 'text') {
      const root = input.selector ? p.locator(input.selector).first() : p.locator('body');
      const text = await root.innerText({ timeout: ACTION_TIMEOUT });
      return { ...(await state()), mode: modeName, truncated: text.length > max, text: text.slice(0, max) };
    }
    if (modeName === 'html') {
      const html = await p.locator(input.selector || 'html').first().evaluate((node) => node.outerHTML, null, { timeout: ACTION_TIMEOUT });
      return { ...(await state()), mode: modeName, truncated: html.length > max, text: html.slice(0, max) };
    }
    if (modeName === 'layout') {
      const limit = Math.min(Number(input.limit) || 20, 100);
      const elements = await p.locator(input.selector || 'body *').evaluateAll(
        (nodes, limit) => {
          const describe = (node) =>
            node
              ? `${node.tagName.toLowerCase()}${node.id ? `#${node.id}` : ''}${node.classList.length ? `.${[...node.classList].slice(0, 3).join('.')}` : ''}`
              : null;
          return nodes.slice(0, limit).map((node) => {
            const box = node.getBoundingClientRect();
            const style = getComputedStyle(node);
            const visible = box.width > 0 && box.height > 0 && style.visibility !== 'hidden' && style.display !== 'none' && Number(style.opacity) > 0;
            const cx = box.left + box.width / 2;
            const cy = box.top + box.height / 2;
            const inViewport = cx >= 0 && cy >= 0 && cx < innerWidth && cy < innerHeight;
            const top = inViewport ? document.elementFromPoint(cx, cy) : null;
            const covered = top && top !== node && !node.contains(top) && !top.contains(node) ? describe(top) : null;
            return {
              element: describe(node),
              text: (node.innerText || node.value || '').trim().replace(/\s+/g, ' ').slice(0, 120) || undefined,
              box: { x: Math.round(box.left), y: Math.round(box.top), width: Math.round(box.width), height: Math.round(box.height) },
              visible,
              inViewport,
              coveredBy: covered || undefined,
              overflowing: node.scrollWidth > node.clientWidth + 1 || node.scrollHeight > node.clientHeight + 1 ? true : undefined,
              style: {
                display: style.display,
                position: style.position,
                zIndex: style.zIndex,
                color: style.color,
                background: style.backgroundColor,
                fontSize: style.fontSize,
                fontWeight: style.fontWeight,
                opacity: style.opacity,
                overflow: style.overflow,
              },
            };
          });
        },
        limit,
      );
      const count = await p.locator(input.selector || 'body *').count();
      const page = await p.evaluate(() => ({
        scrollWidth: document.documentElement.scrollWidth,
        scrollHeight: document.documentElement.scrollHeight,
        innerWidth,
        innerHeight,
      }));
      return {
        ...(await state()),
        mode: modeName,
        matched: count,
        // A mobile browser widens its layout viewport to fit content that is too wide.
        page: { ...page, deviceWidth: mode.width, horizontalOverflow: page.scrollWidth > mode.width },
        elements,
      };
    }
    throw new Refusal('invalid_input', 'mode: aria, text, html or layout');
  },

  async interact(input) {
    const p = await current();
    const mark = seq;
    const action = input.action;
    const timeout = ACTION_TIMEOUT;
    switch (action) {
      case 'click':
        await targetOf(p, input).click({ timeout, clickCount: input.clickCount || 1, button: input.button || 'left' });
        break;
      case 'hover':
        await targetOf(p, input).hover({ timeout });
        break;
      case 'focus':
        await targetOf(p, input).focus({ timeout });
        break;
      case 'fill':
        await targetOf(p, input).fill(String(input.value ?? ''), { timeout });
        break;
      case 'type':
        await targetOf(p, input).pressSequentially(String(input.value ?? ''), { timeout, delay: 10 });
        break;
      case 'clear':
        await targetOf(p, input).clear({ timeout });
        break;
      case 'press': {
        const locator = locate(p, input);
        if (locator) await locator.press(input.key, { timeout });
        else await p.keyboard.press(input.key);
        break;
      }
      case 'select':
        await targetOf(p, input).selectOption(input.values || [String(input.value ?? '')], { timeout });
        break;
      case 'check':
        await targetOf(p, input).check({ timeout });
        break;
      case 'uncheck':
        await targetOf(p, input).uncheck({ timeout });
        break;
      case 'scroll': {
        const locator = locate(p, input);
        if (locator) await locator.scrollIntoViewIfNeeded({ timeout });
        else await p.mouse.wheel(Number(input.x) || 0, Number(input.y) || 0);
        break;
      }
      case 'wait': {
        const locator = locate(p, input);
        if (locator) await locator.first().waitFor({ state: input.state || 'visible', timeout: Math.min(Number(input.ms) || timeout, 15000) });
        else await p.waitForTimeout(Math.min(Number(input.ms) || 500, 10000));
        break;
      }
      default:
        throw new Refusal('invalid_input', 'action: click, hover, focus, fill, type, clear, press, select, check, uncheck, scroll or wait');
    }
    await settle(await current());
    const result = await state({ action, ...since(mark) });
    if (input.screenshot) result.screenshot = await screenshot({ ...input, selector: undefined, fullPage: false });
    return result;
  },

  async console(input) {
    const after = Number(input.after) || 0;
    const levels = input.levels?.length ? input.levels : null;
    const limit = Math.min(Number(input.limit) || 50, 200);
    const matching = consoleLog.filter((entry) => entry.seq > after && (!levels || levels.includes(entry.level)));
    const entries = matching.slice(0, limit);
    return {
      ...(await state()),
      entries,
      more: matching.length > entries.length,
      nextAfter: entries.length ? entries[entries.length - 1].seq : after,
      cursor: seq,
    };
  },

  async network(input) {
    if (input.bodyOf != null) {
      const response = bodies.get(Number(input.bodyOf));
      if (!response) throw new Refusal('not_found', 'No kept response with this seq (the last 200 responses are kept)');
      const max = Math.min(Number(input.maxBytes) || 32768, 131072);
      const mimeType = (response.headers()['content-type'] || '').split(';')[0];
      const textual = /^text\/|json|xml|javascript|graphql|x-www-form-urlencoded/.test(mimeType);
      const body = await response.body().catch(() => null);
      if (!body) return { seq: Number(input.bodyOf), status: response.status(), mimeType, bytes: null, note: 'The body is not available (redirect, or the page navigated away)' };
      return {
        seq: Number(input.bodyOf),
        url: redactUrl(response.url()),
        status: response.status(),
        mimeType,
        bytes: body.length,
        truncated: textual && body.length > max,
        text: textual ? body.subarray(0, max).toString('utf8') : undefined,
        note: textual ? undefined : 'Binary body: only its size is returned',
      };
    }
    const after = Number(input.after) || 0;
    const limit = Math.min(Number(input.limit) || 50, 200);
    const types = input.types?.length ? input.types : null;
    const matching = network.filter(
      (entry) =>
        entry.seq > after &&
        (!input.failedOnly || entry.failure || entry.status >= 400) &&
        (!types || types.includes(entry.type)) &&
        (!input.urlContains || entry.url.includes(input.urlContains)),
    );
    const entries = [];
    for (const entry of matching.slice(0, limit)) {
      const item = {
        seq: entry.seq,
        at: entry.at,
        method: entry.method,
        url: entry.url,
        type: entry.type,
        navigation: entry.navigation,
        status: entry.status,
        mimeType: entry.mimeType,
        ms: entry.ms,
        failure: entry.failure,
        pending: entry.status == null && !entry.failure ? true : undefined,
      };
      if (input.headers) {
        item.requestHeaders = redactHeaders(await entry.request.allHeaders().catch(() => entry.request.headers()));
        if (entry.response) item.responseHeaders = redactHeaders(await entry.response.allHeaders().catch(() => entry.response.headers()));
      }
      entries.push(item);
    }
    return {
      ...(await state()),
      entries,
      more: matching.length > entries.length,
      nextAfter: entries.length ? entries[entries.length - 1].seq : after,
      cursor: seq,
    };
  },

  async close() {
    const was = Boolean(context);
    if (context) await context.close().catch(() => {});
    context = null;
    page = null;
    mode = null;
    return { closed: was };
  },
};

// ------------------------------------------------------------------ loop

const output = (value) => process.stdout.write(`${JSON.stringify(value)}\n`);
let queue = Promise.resolve();

async function handle(line) {
  let request;
  try {
    request = JSON.parse(line);
  } catch {
    return output({ id: null, ok: false, code: 'invalid_input', message: 'Not JSON' });
  }
  const { id, op } = request;
  try {
    if (op !== 'init' && !settings) throw new Refusal('invalid_input', 'init first');
    const run = Object.hasOwn(actions, op) ? actions[op] : null;
    if (!run || (op === 'init' && settings)) throw new Refusal('invalid_input', `Unknown operation ${op}`);
    output({ id, ok: true, result: await run(request) });
  } catch (error) {
    const code = error instanceof Refusal ? error.code : error?.name === 'TimeoutError' ? 'action_timeout' : 'browser_error';
    const message = String(error?.message || error).split('\n').slice(0, 6).join('\n');
    output({ id, ok: false, code, message: clip(message, 1500) });
  }
}

async function shutdown() {
  if (context) await context.close().catch(() => {});
  process.exit(0);
}

if (process.argv[2] !== '--test') {
  const lines = createInterface({ input: process.stdin });
  lines.on('line', (line) => {
    queue = queue.then(() => handle(line));
  });
  // The agent went away (or ended the session): close the browser with it.
  lines.on('close', () => queue.then(shutdown));
  process.on('SIGTERM', shutdown);
}
