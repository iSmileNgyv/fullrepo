// Test web application for the S4 browser checks (tests/native.rs). Node.js only, no packages.
//   node browser-app.mjs <port>
// Every request is counted per Host and path at GET /hits, so a test can prove that a request the
// browser should have blocked never arrived. `blocked.test` is mapped to 127.0.0.1 inside the test's
// Chromium only, so it reaches this server while not being a loopback name.
import { createServer } from 'node:http';
import { createHash } from 'node:crypto';

const port = Number(process.argv[2]);
const hits = {};
const BLOCKED = `http://blocked.test:${port}`;
const TOKEN = `ghp_${'a'.repeat(36)}`;

const page = (title, body) =>
  `<!doctype html><html><head><meta charset="utf-8"><title>${title}</title></head><body>${body}</body></html>`;

const pages = {
  '/form': page(
    'Form',
    `<form id="f">
      <label>Name <input id="name" name="name"></label>
      <label>Notes <textarea id="notes" name="notes"></textarea></label>
      <label>Plan <select id="plan" name="plan"><option value="free">Free</option><option value="plus">Plus</option><option value="team">Team</option></select></label>
      <label><input type="checkbox" id="terms" name="terms"> I agree</label>
      <button type="submit">Send</button>
    </form>
    <p id="result"></p>
    <script>
      document.getElementById('f').addEventListener('submit', async (event) => {
        event.preventDefault();
        const data = new FormData(event.target);
        const text = 'name=' + data.get('name') + ';notes=' + data.get('notes') + ';plan=' + data.get('plan') + ';terms=' + (data.get('terms') ? 'yes' : 'no');
        const answer = await fetch('/api/echo?token=query-secret-1&user=alice&code=oauth-code-2', {
          method: 'POST',
          headers: { 'Authorization': 'Bearer header-secret-3', 'X-Api-Key': 'key-secret-4', 'X-Session-Id': 'session-secret-5', 'Content-Type': 'text/plain' },
          body: text,
        }).then((r) => r.text());
        document.getElementById('result').textContent = answer;
        console.log('submitted with ${TOKEN}');
      });
    </script>`,
  ),
  '/landing': page('Landing', '<h1>Landing</h1>'),
  '/sub': page(
    'Subresources',
    `<h1>Subresources</h1>
     <img src="${BLOCKED}/pixel.png">
     <script src="${BLOCKED}/script.js"></script>
     <iframe src="${BLOCKED}/frame"></iframe>
     <p id="ws"></p>
     <script>
       fetch('${BLOCKED}/api/data').catch(() => {});
       const out = [];
       const open = (url, name) => new Promise((done) => {
         let first = true;
         const once = (text) => { if (first) { first = false; out.push(name + ':' + text); } done(); };
         const socket = new WebSocket(url);
         socket.onmessage = (m) => { once(m.data); socket.close(); };
         socket.onerror = () => once('error');
         setTimeout(() => once('timeout'), 3000);
       });
       Promise.all([open('ws://127.0.0.1:${port}/ws', 'local'), open('ws://blocked.test:${port}/ws', 'blocked')])
         .then(() => { document.getElementById('ws').textContent = out.sort().join(' '); });
     </script>`,
  ),
};

const server = createServer((request, response) => {
  const url = new URL(request.url, `http://${request.headers.host}`);
  const key = `${request.headers.host.split(':')[0]} ${url.pathname}`;
  if (url.pathname !== '/hits') hits[key] = (hits[key] || 0) + 1;
  if (url.pathname === '/hits') {
    response.writeHead(200, { 'Content-Type': 'application/json' });
    return response.end(JSON.stringify(hits));
  }
  if (url.pathname === '/redirect-out') {
    response.writeHead(302, { Location: `${BLOCKED}/landing` });
    return response.end();
  }
  if (url.pathname === '/redirect-in') {
    response.writeHead(302, { Location: '/landing' });
    return response.end();
  }
  if (url.pathname === '/api/echo') {
    let body = '';
    request.on('data', (chunk) => (body += chunk));
    request.on('end', () => {
      response.writeHead(200, { 'Content-Type': 'text/plain', 'Set-Cookie': 'sid=cookie-secret-6; Path=/; HttpOnly', 'X-Auth-Token': 'response-secret-7' });
      response.end(`received ${body} ${TOKEN}`);
    });
    return;
  }
  if (pages[url.pathname]) {
    response.writeHead(200, { 'Content-Type': 'text/html; charset=utf-8', 'Set-Cookie': 'pref=dark; Path=/' });
    return response.end(pages[url.pathname]);
  }
  response.writeHead(404, { 'Content-Type': 'text/plain' });
  response.end('not found');
});

// A minimal WebSocket: handshake and one text frame.
server.on('upgrade', (request, socket) => {
  const key = `${request.headers.host.split(':')[0]} ws`;
  hits[key] = (hits[key] || 0) + 1;
  const accept = createHash('sha1').update(`${request.headers['sec-websocket-key']}258EAFA5-E914-47DA-95CA-C5AB0DC85B11`).digest('base64');
  socket.write(`HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: ${accept}\r\n\r\n`);
  const text = Buffer.from('hello');
  socket.write(Buffer.concat([Buffer.from([0x81, text.length]), text]));
  socket.on('error', () => {});
  socket.on('data', () => socket.end());
});

server.listen(port, '127.0.0.1', () => console.log(`listening ${port}`));
