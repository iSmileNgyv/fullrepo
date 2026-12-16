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
import { existsSync, mkdirSync, writeFileSync, openSync, closeSync, fstatSync, readSync, lstatSync, constants as fsConstants } from 'node:fs';
import { createHash, randomUUID } from 'node:crypto';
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
const consoleLog = [];
const network = [];
const bodies = new Map(); // seq -> Response, the most recent MAX_BODIES
let seq = 0;
const watched = new WeakSet();
// Browser handoff: while a person has control of the browser, nothing they do is recorded (console,
// network, blocked addresses) and every AI operation but handoff_status and close is refused.
let quiet = false;
let human = null; // the current or last handoff, see `handoff`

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
    // Sign-in callbacks of single-page apps put codes and tokens in the fragment.
    if (url.hash.includes('=')) {
      const params = new URLSearchParams(url.hash.slice(1));
      let secret = false;
      for (const key of [...params.keys()]) {
        if (SECRET_PARAM.test(key)) {
          params.set(key, 'redacted');
          secret = true;
        }
      }
      if (secret) url.hash = params.toString();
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
    if (quiet) return;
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
    if (quiet) return;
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
    if (quiet) return;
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
    // A browser may reset any connection (a closing page, a refused one): never an uncaught error.
    request.on('error', () => {});
    response.on('error', () => {});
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
    client.on('error', () => {});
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
    client.on('error', () => {});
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
  server.on('clientError', (error, socket) => socket.destroy());
  proxy = new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => resolve(`http://127.0.0.1:${server.address().port}`));
  });
  return proxy;
}

/**
 * Opens the project's profile in `engine`: for the AI, headless unless the owner asked otherwise and
 * sized like `mode`; for a person (`forPerson`, browser handoff), always in a visible window of its own
 * size, without emulation. The same network boundary applies to both.
 */
async function launch(forPerson = false) {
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
  const args = [];
  if (engine === 'chromium') {
    // Tests only: resolve names such as blocked.test to loopback inside this browser.
    if (settings.hostRules) args.push(`--host-resolver-rules=${settings.hostRules}`);
    // Tests only: lets the test act as the person in the visible window.
    if (forPerson && settings.testDebugPort) args.push(`--remote-debugging-port=${settings.testDebugPort}`);
  }
  const view = forPerson
    ? { viewport: null }
    : {
        viewport: { width: mode.width, height: mode.height },
        deviceScaleFactor: mode.deviceScaleFactor,
        // Firefox has no mobile emulation: phone size, touch and user agent only.
        isMobile: engine === 'firefox' ? undefined : mode.isMobile,
        hasTouch: mode.hasTouch,
        userAgent: mode.isMobile ? MOBILE_AGENT : undefined,
      };
  try {
    context = await type.launchPersistentContext(profileDir, {
      headless: forPerson ? false : settings.headless,
      ...view,
      acceptDownloads: false,
      serviceWorkers: 'block',
      ...network,
      args,
    });
  } catch (error) {
    const text = String(error?.message || error);
    if (forPerson && !/ProcessSingleton|SingletonLock|profile.*in use|already running/i.test(text)) {
      const reason = (text.match(/\[err\] (?!\*\*\*)(.*)/) || [])[1] || text.split('\n')[0];
      throw new Refusal(
        'handoff_unavailable',
        `A visible ${engine} window could not open on the device (${clip(reason, 300)}). It needs a desktop session: on Linux DISPLAY or WAYLAND_DISPLAY, on Windows WSLg`,
      );
    }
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
  if (quiet) {
    // Only which origins were refused is kept, for a single note after the handoff.
    try {
      human?.blocked.add(new URL(url).origin);
    } catch {}
    return;
  }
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
  const sha256 = createHash('sha256').update(png).digest('hex');
  const artifactId = `shot-${randomUUID()}-${sha256}`;
  const path = join(settings.shotsDir, `${artifactId}.png`);
  writeFileSync(path, png, { mode: 0o600, flag: 'wx' });
  const budget = Math.max(0, Number(input.maxImageBytes) || 0);
  const size = dimensions(png);
  const shot = { path, artifactId, sha256, mimeType: 'image/png', width: size?.width, height: size?.height, bytes: png.length, truncatedAt: truncated ? FULL_PAGE_MAX_HEIGHT : undefined };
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

// Only original screenshots in this session may be exported. No caller-supplied paths,
// no arbitrary files, no network or credentials. All bytes are checked against the
// digest in the ID; the browser's existing retention/reaping policy applies.
const ARTIFACT_MAX = 20 * 1024 * 1024;
const ARTIFACT_CHUNK = 64 * 1024;
export function readArtifact(input, shotsDir = settings.shotsDir) {
  const id = input.artifactId;
  if (typeof id !== 'string' || !/^shot-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}-[0-9a-f]{64}$/.test(id)) {
    throw new Refusal('invalid_input', 'Use the artifactId returned by a screenshot in this workspace');
  }
  const offset = input.offset ?? 0;
  const length = input.length ?? ARTIFACT_CHUNK;
  if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(length) || length < 1 || length > ARTIFACT_CHUNK) {
    throw new Refusal('invalid_input', 'offset must be nonnegative and length must be 1..65536');
  }
  let fd;
  try {
    if (!lstatSync(shotsDir).isDirectory()) throw new Error('not a directory');
    fd = openSync(join(shotsDir, id + '.png'), fsConstants.O_RDONLY | fsConstants.O_NOFOLLOW | fsConstants.O_NONBLOCK);
    const stat = fstatSync(fd);
    if (!stat.isFile() || stat.size > ARTIFACT_MAX || stat.nlink !== 1) {
      throw new Refusal('artifact_invalid', 'Not a regular screenshot of at most 20 MiB');
    }
    // Bounded reads even if a local process changes the file after fstat.
    const data = Buffer.alloc(stat.size + 1);
    let count = 0;
    while (count < data.length) {
      const n = readSync(fd, data, count, data.length - count, count);
      if (n === 0) break;
      count += n;
    }
    if (count !== stat.size) throw new Refusal('artifact_changed', 'Screenshot changed after capture');
    const bytes = data.subarray(0, count);
    const sha256 = createHash('sha256').update(bytes).digest('hex');
    if (sha256 !== id.slice(-64)) throw new Refusal('artifact_changed', 'Screenshot changed after capture');
    if (offset > bytes.length) throw new Refusal('invalid_input', 'Offset exceeds screenshot size');
    const chunk = bytes.subarray(offset, offset + length);
    return { artifactId: id, mimeType: 'image/png', sha256, bytes: bytes.length,
      offset, nextOffset: offset + chunk.length, eof: offset + chunk.length === bytes.length,
      encoding: 'base64', data: chunk.toString('base64') };
  } catch (err) {
    if (err instanceof Refusal) throw err;
    throw new Refusal('artifact_not_found', 'Screenshot unavailable in this workspace or expired');
  } finally {
    if (fd !== undefined) closeSync(fd);
  }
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

// ------------------------------------------------------------------ browser handoff

// A person takes over the session's browser, for what the AI must not do or see: signing in, MFA, a
// CAPTCHA. The headless browser closes and the same profile opens in a visible window, with the same
// network boundary. Nothing that happens there is recorded or returned. A separate tab on a private
// address with a random token holds Resume AI and Cancel: pages cannot reach it, so only the person
// can hand control back. On Resume the window closes and the profile opens again for the AI with the
// cookies and the storage of the page the person ended on, all carried in this process only.

const HANDOFF_ORIGIN = 'http://fullrepo-handoff.localhost';
const HANDOFF_DEFAULT_SECONDS = 600;
const HANDOFF_MIN_SECONDS = 30;
const HANDOFF_MAX_SECONDS = 1800;
const HANDOFF_WAIT_MAX = 20000;
const ACTIVE = ['starting', 'waiting', 'resuming', 'ending'];
// Sign-in callback parameters: used once, they must not be opened again after the handoff.
const CALLBACK_SIGNS = ['code', 'id_token', 'access_token'];
const CALLBACK_PARAMS = [...CALLBACK_SIGNS, 'state', 'session_state', 'iss', 'token_type', 'expires_in', 'scope', 'authuser', 'prompt'];

const handoffActive = () => Boolean(human && ACTIVE.includes(human.state));

/** The URL without the parameters of a sign-in callback (in the query or the fragment). */
export function withoutCallback(text) {
  let url;
  try {
    url = new URL(text);
  } catch {
    return text;
  }
  const strip = (params) => {
    if (!CALLBACK_SIGNS.some((name) => params.has(name))) return false;
    for (const name of CALLBACK_PARAMS) params.delete(name);
    return true;
  };
  strip(url.searchParams);
  if (url.hash.includes('=')) {
    const params = new URLSearchParams(url.hash.slice(1));
    if (strip(params)) url.hash = params.toString();
  }
  return url.href;
}

/** What a browser hands to the next one: cookies, and the storage of the page `from`'s origin. */
async function capture(from) {
  const carried = { cookies: [], storage: null, url: null };
  if (!context) return carried;
  carried.cookies = await context.cookies().catch(() => []);
  if (from && !from.isClosed()) {
    carried.url = from.url();
    let origin = null;
    try {
      origin = new URL(carried.url).origin;
    } catch {}
    if (origin && origin !== 'null' && allowedUrl(carried.url, settings.origins)) {
      const storage = await from
        .evaluate(() => ({ local: Object.entries(localStorage), session: Object.entries(sessionStorage) }))
        .catch(() => null);
      if (storage) carried.storage = { origin, ...storage };
    }
  }
  return carried;
}

/**
 * Puts `carried` into the open context: the cookies (also those of the session only, which a profile
 * does not keep), then the storage, set on a blank page of its origin that never reaches the network.
 */
async function restore(target, carried) {
  for (const cookie of carried.cookies) await context.addCookies([cookie]).catch(() => {});
  const storage = carried.storage;
  if (!storage || (!storage.local.length && !storage.session.length)) return;
  const blank = `${storage.origin}/__fullrepo_restore__`;
  await target.route(blank, (route) =>
    route.fulfill({ status: 200, contentType: 'text/html', body: '<!doctype html><title></title>' }),
  );
  try {
    await target.goto(blank, { waitUntil: 'commit', timeout: NAV_TIMEOUT });
    await target.evaluate((storage) => {
      for (const [key, value] of storage.local) localStorage.setItem(key, value);
      for (const [key, value] of storage.session) sessionStorage.setItem(key, value);
    }, storage);
  } catch {
  } finally {
    await target.unroute(blank).catch(() => {});
  }
}

const escapeHtml = (text) =>
  String(text).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' })[c]);

function controlPage(h) {
  const reason = h.reason ? `<p class="reason"><b>The AI asks:</b> ${escapeHtml(h.reason)}</p>` : '';
  return `<!doctype html><html><head><meta charset="utf-8"><title>AI paused: you have the browser</title>
<style>
  body{font:15px/1.5 system-ui,-apple-system,"Segoe UI",sans-serif;max-width:560px;margin:48px auto;padding:0 20px;color:#1a1a1a}
  h1{font-size:22px;margin:0 0 8px} .muted{color:#555} .reason{background:#f3f3f3;padding:10px 12px;border-radius:6px}
  .actions{display:flex;gap:12px;margin:24px 0} button{font:inherit;padding:10px 18px;border-radius:6px;border:1px solid #888;cursor:pointer;background:#fff}
  button.primary{background:#1f6feb;border-color:#1f6feb;color:#fff} button:disabled{opacity:.5;cursor:default}
  #done{font-weight:600}
</style></head><body>
<h1>The AI is paused. You have the browser.</h1>
<p class="muted">FullRepo opened this window on your device with the project's own browser profile, for
<b>${escapeHtml(h.origin)}</b>. Do what is needed in the other tab: sign in, confirm a code, solve a check.
The AI cannot see this window, take screenshots or read what you type while it is open.</p>
${reason}
<p class="muted">Never type a password in this tab. When you are done, come back here.</p>
<div class="actions">
  <button class="primary" id="resume">Resume AI</button>
  <button id="cancel">Cancel</button>
</div>
<p id="done" role="status"></p>
<p class="muted">Resume AI closes this window and gives the AI the browser as you left it, signed in. Cancel
closes it and gives the AI nothing. Without either, it closes by itself at <span id="until"></span>.</p>
<script>
  document.getElementById('until').textContent = new Date(${JSON.stringify(h.expiresAt)}).toLocaleTimeString();
  for (const action of ['resume', 'cancel']) {
    document.getElementById(action).addEventListener('click', async () => {
      for (const b of document.querySelectorAll('button')) b.disabled = true;
      const answer = await fetch(location.pathname + '/' + action, { method: 'POST' }).then((r) => r.json()).catch(() => ({}));
      document.getElementById('done').textContent = answer.accepted
        ? (action === 'resume' ? 'Handing the browser back to the AI. This window closes.' : 'Cancelled. This window closes.')
        : 'This handoff has already ended.';
    });
  }
</script></body></html>`;
}

/** The tab with Resume AI and Cancel; opened again if the person closes it while the handoff lasts. */
async function openControl(h) {
  const control = await h.context.newPage();
  h.control = control;
  // Routed on this tab only: requests of other pages to this address never reach it.
  await control.route(`${HANDOFF_ORIGIN}/**`, (route) => answerControl(h, route).catch(() => {}));
  control.on('close', () =>
    setTimeout(() => {
      if (human === h && h.state === 'waiting' && h.control === control && h.context.pages().length > 0) {
        openControl(h).catch(() => {});
      }
    }, 500),
  );
  await control.goto(`${HANDOFF_ORIGIN}/${h.token}`);
}

async function answerControl(h, route) {
  const base = `/${h.token}`;
  const request = route.request();
  const path = new URL(request.url()).pathname;
  if (request.method() === 'GET' && path === base) {
    return route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: controlPage(h) });
  }
  const action = request.method() === 'POST' && { [`${base}/resume`]: 'resume', [`${base}/cancel`]: 'cancel' }[path];
  if (!action) return route.fulfill({ status: 404, body: '' });
  const accepted = human === h && h.state === 'waiting';
  await route.fulfill({ status: 200, contentType: 'application/json', body: JSON.stringify({ accepted }) });
  if (accepted) {
    setTimeout(() => (action === 'resume' ? resumeAi(h) : endHandoff(h, 'cancelled', 'Cancelled on the device')), 300);
  }
}

function handoffView(h) {
  if (!h) return { handoff: 'none' };
  const ended = !ACTIVE.includes(h.state);
  return {
    handoff: h.state === 'starting' ? 'waiting' : h.state,
    handoffId: h.id,
    origin: h.origin,
    reason: h.reason || undefined,
    startedAt: h.startedAt,
    expiresAt: h.expiresAt,
    endedAt: h.endedAt,
    detail: h.detail,
    blockedOrigins: ended && h.blocked.size ? [...h.blocked].slice(0, 20) : undefined,
  };
}

function settleHandoff(h, outcome, detail) {
  h.state = outcome;
  h.detail = detail;
  h.endedAt = new Date().toISOString();
  clearTimeout(h.timer);
  quiet = false;
  if (h.blocked.size) {
    // Origins only: the addresses themselves may carry what the person typed or received.
    remember(consoleLog, {
      seq: ++seq,
      at: h.endedAt,
      level: 'blocked',
      text: `During the browser handoff, requests to ${[...h.blocked].slice(0, 20).join(', ')} were blocked: not allowed origins`,
    });
  }
  for (const wake of h.waiters.splice(0)) wake();
}

/** The profile opens for the AI again with `carried` (cookies, storage) at its page, then `outcome`. */
async function giveBack(h, carried, outcome, detail) {
  try {
    await launch();
    await restore(page, carried);
    const url = carried.url && allowedUrl(carried.url, settings.origins) ? withoutCallback(carried.url) : null;
    if (url && url !== 'about:blank') await page.goto(url, { timeout: NAV_TIMEOUT }).catch(() => {});
    await settle(page);
    settleHandoff(h, outcome, detail);
  } catch (error) {
    if (context) await context.close().catch(() => {});
    context = null;
    page = null;
    // The AI's next call opens a new browser.
    const reason = clip(String(error?.message || error).split('\n')[0], 300);
    if (outcome === 'resumed') settleHandoff(h, 'failed', reason);
    else settleHandoff(h, outcome, `${detail}; the browser opens again on the next call`);
  }
}

/**
 * Cancel, timeout or a closed window: the window closes and nothing of it is passed on. The AI gets its
 * browser back as it was before the request (`reopen`), or, when it closed it itself, none.
 */
async function endHandoff(h, outcome, detail, reopen = true) {
  if (human !== h || !['starting', 'waiting'].includes(h.state)) return;
  h.state = 'ending';
  h.closing = true;
  clearTimeout(h.timer);
  if (context === h.context) {
    context = null;
    page = null;
  }
  await h.context?.close().catch(() => {});
  if (reopen && h.before?.url && h.before.url !== 'about:blank') await giveBack(h, h.before, outcome, detail);
  else settleHandoff(h, outcome, detail);
}

/** Resume AI: the profile opens for the AI again, with what the person's browser holds, at their page. */
async function resumeAi(h) {
  if (human !== h || h.state !== 'waiting') return;
  h.state = 'resuming';
  clearTimeout(h.timer);
  let carried;
  try {
    const open = h.context.pages().filter((p) => p !== h.control && !p.isClosed());
    const last = h.page && !h.page.isClosed() ? h.page : open[open.length - 1];
    carried = await capture(last);
  } catch {
    carried = { cookies: [], storage: null, url: null };
  }
  h.closing = true;
  context = null;
  page = null;
  await h.context.close().catch(() => {});
  await giveBack(h, carried, 'resumed', 'Handed back on the device');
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
      testDebugPort: Number(input.testDebugPort) || null,
      testHandoffMs: Number(input.testHandoffMs) || null,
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

  async artifact_read(input) {
    return readArtifact(input);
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

  /** Browser handoff: the person gets the browser in a visible window; see the section above. */
  async handoff(input) {
    if (handoffActive()) {
      throw new Refusal('handoff_active', 'A handoff is already waiting for the person on the device: see browser_handoff_status');
    }
    const target = input.url || (context && page && !page.isClosed() ? page.url() : null);
    if (!target || target === 'about:blank') {
      throw new Refusal('invalid_input', 'Open the page first (browser_navigate) or give url: the page where the person takes over');
    }
    if (!allowedUrl(target, settings.origins)) {
      throw new Refusal('origin_not_allowed', 'The handoff page must be on loopback or an origin the device owner allowed (fr agent share --browser-origin)');
    }
    const seconds = Math.min(HANDOFF_MAX_SECONDS, Math.max(HANDOFF_MIN_SECONDS, Number(input.timeoutSeconds) || HANDOFF_DEFAULT_SECONDS));
    const ms = settings.testHandoffMs || seconds * 1000;
    const { randomBytes, randomUUID } = await import('node:crypto');
    const h = {
      id: `hof_${randomUUID().replaceAll('-', '')}`,
      token: randomBytes(24).toString('base64url'),
      state: 'starting',
      origin: new URL(target).origin,
      reason: input.reason ? clip(String(input.reason), 300) : null,
      startedAt: new Date().toISOString(),
      expiresAt: new Date(Date.now() + ms).toISOString(),
      blocked: new Set(),
      waiters: [],
    };
    mode = mode || { name: 'desktop', ...PRESETS.desktop };
    const carried = await capture(context ? page : null);
    h.before = carried;
    human = h;
    quiet = true;
    if (context) await context.close().catch(() => {});
    context = null;
    page = null;
    try {
      await launch(true);
      h.context = context;
      h.page = page;
      await restore(page, carried);
      await openControl(h);
    } catch (error) {
      await context?.close().catch(() => {});
      context = null;
      page = null;
      settleHandoff(h, 'failed', clip(String(error?.message || error).split('\n')[0], 300));
      throw error;
    }
    h.context.on('close', () => {
      if (!h.closing) {
        if (context === h.context) {
          context = null;
          page = null;
        }
        endHandoff(h, 'cancelled', 'The window was closed on the device');
      }
    });
    h.page.goto(withoutCallback(target), { timeout: NAV_TIMEOUT }).catch(() => {});
    await h.page.bringToFront().catch(() => {});
    h.state = 'waiting';
    h.timer = setTimeout(() => endHandoff(h, 'timed_out', 'Nobody handed the browser back in time'), ms);
    return handoffView(h);
  },

  /** Where the handoff is; with `wait`, waits up to that many seconds for it to end. */
  async handoff_status(input) {
    const h = human;
    const wait = Math.min(HANDOFF_WAIT_MAX, Math.max(0, Number(input.wait) || 0) * 1000);
    if (h && ACTIVE.includes(h.state) && wait) {
      await new Promise((resolve) => {
        const timer = setTimeout(resolve, wait);
        h.waiters.push(() => {
          clearTimeout(timer);
          resolve();
        });
      });
    }
    const view = handoffView(h);
    // Ended: the page the AI now has, as any other answer describes it.
    if (h && !ACTIVE.includes(h.state) && context && human === h) view.page = await state();
    return view;
  },

  async close() {
    if (handoffActive()) {
      // The AI withdraws its request: the person's window closes.
      const h = human;
      if (h.state !== 'waiting') throw new Refusal('handoff_active', 'The handoff is ending: ask browser_handoff_status');
      await endHandoff(h, 'cancelled', 'Cancelled by the AI (browser_close)', false);
      return { closed: true, handoff: 'cancelled' };
    }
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
    if (handoffActive() && !['handoff_status', 'close'].includes(op)) {
      throw new Refusal(
        'handoff_active',
        'A person has control of the browser on the device (browser handoff): nothing can be seen or done in it until they hand it back. Wait with browser_handoff_status',
      );
    }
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
  // Pages, windows and timers act on their own (browser handoff): a failure there is logged on the
  // device and must not end the driver, which holds the session's browser.
  process.on('unhandledRejection', (error) => console.error('unhandled', error?.stack || error));
  process.on('uncaughtException', (error) => {
    console.error('uncaught', error?.stack || error);
    process.exit(1);
  });
  process.on('exit', (code) => console.error(`driver exits (${code})`));
}
