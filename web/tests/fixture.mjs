// Local contract fixture for the browser suite. The application never imports it.
import { createServer } from 'node:http'

const date = '2026-11-29T14:30:00Z'
const repoKey = 'orbit-api'
const base = 'a'.repeat(40)
const head = 'b'.repeat(40)
const ref = 'feature/dispatch'
const repository = (id, key, name, description, privateRepo = true) => ({
  id, key, name, description, privateRepo, versioningMode: 'project',
  defaultBranch: 'main', releaseEnabled: false, ownerUid: 'fixture-user', createdAt: date, updatedAt: date,
})
const repos = [
  repository(1, repoKey, 'Orbit API', 'Event ingestion and delivery for the Orbit platform.'),
  repository(2, 'console', 'Orbit Console', 'Internal operations console for release and delivery workflows.'),
  repository(3, 'sdk', 'Orbit SDK', 'Typed client libraries and integration examples.', false),
]
const self = { userId: 3, userUid: 'fixture-user', email: 'sam@example.test', displayName: 'Sam Rivera' }
const refs = { defaultBranch: 'main', branches: { main: base, [ref]: head }, tags: { 'v1.2.0': base } }
const commit = { id: head, parent: base, mergeParent: null, authorUid: 'fixture-user', authorName: 'Sam Rivera', branch: ref, message: 'Add dispatch retries and typed delivery events', timestamp: date, files: {} }
const pull = { id: 17, title: 'Add dispatch retries', description: 'Adds retry handling and preserves the original delivery ID.', status: 'OPEN', sourceBranch: ref, targetBranch: 'main',
  sourceHeadCommitId: head, targetHeadCommitId: base, mergeCommitId: null, createdBy: 'alex@example.test', mergedBy: null, createdAt: date, updatedAt: date, closedAt: null, mergedAt: null }
const initialRule = { kind: 'branch_review', enabled: true, config: { branches: ['main'], approvals: 1 },
  description: 'Require human review before merging into selected branches.', updatedAt: null, updatedBy: null }
const initialToken = { id: 1, tokenName: 'Workstation', tokenPrefix: 'fixture', expiresAt: null, createdAt: date, lastUsedAt: null, revoked: false, kind: 'ai', agent: 'Claude Code' }
const states = new Map()

function state(cookie) {
  if (!states.has(cookie)) states.set(cookie, { rule: initialRule, token: initialToken, pull, repos: [...repos] })
  return states.get(cookie)
}

const treeEntry = (path, type = 'FILE') => ({ name: path.split('/').at(-1), path, type, blobHash: type === 'FILE' ? head : null, url: null })
const source = [
  'export interface DispatchEvent {',
  '  id: string',
  '  topic: string',
  '  attempts: number',
  '}',
  '',
  'export function dispatchEvent(event: DispatchEvent) {',
  '  return { ...event, attempts: event.attempts + 1 }',
  '}',
  '',
  'export interface DeliveryPolicy {',
  '  maxAttempts: number',
  '  baseDelayMs: number',
  '}',
  '',
  'const defaultPolicy: DeliveryPolicy = {',
  '  maxAttempts: 4,',
  '  baseDelayMs: 250,',
  '}',
  '',
  'export function retryAfter(',
  '  event: DispatchEvent,',
  '  policy = defaultPolicy,',
  '): number | null {',
  '  if (event.attempts >= policy.maxAttempts) return null',
  '',
  '  // Double the delay after each failed delivery.',
  '  return policy.baseDelayMs * 2 ** event.attempts',
  '}',
].join('\n')
const entries = {
  '': [treeEntry('docs', 'DIR'), treeEntry('src', 'DIR'), treeEntry('large', 'DIR'), treeEntry('.editorconfig'),
    treeEntry('README.md'), treeEntry('Dockerfile'), treeEntry('package.json'), treeEntry('tsconfig.json')],
  docs: [treeEntry('docs/delivery.md')],
  src: [treeEntry('src/dispatch.ts'), treeEntry('src/delivery config.ts'), treeEntry('src/literal%20.ts'), treeEntry('src/transport.ts')],
  large: Array.from({ length: 850 }, (_, index) => treeEntry(`large/entry-${index}.ts`)),
}
const diff = {
  baseCommitId: base, headCommitId: head, baseCommitMessage: 'Initialize delivery', headCommitMessage: commit.message,
  files: [{
    oldPath: 'src/dispatch.ts', newPath: 'src/dispatch.ts', changeType: 'MODIFIED',
    oldBlobHash: base, newBlobHash: head, linesAdded: 2, linesDeleted: 1, totalChanges: 3, binary: false,
    patch: '@@ -6,3 +6,4 @@\n export function dispatchEvent(event: DispatchEvent) {\n-  return event\n+  const attempts = event.attempts + 1\n+  return { ...event, attempts }\n }',
  }],
  stats: { filesChanged: 1, filesAdded: 0, filesModified: 1, filesDeleted: 0, totalLinesAdded: 2, totalLinesDeleted: 1, totalChanges: 3 },
  identical: false,
}
const names = ['Read', 'Pull', 'Push', 'CreateBranch', 'DeleteBranch', 'Merge', 'CreateTag', 'DeleteTag', 'ManageRepo', 'BypassTaskPolicy']
const data = {
  '/sync/refs': refs,
  '/commits': { commits: [commit], hasMore: false },
  '/branches': { defaultBranch: 'main', totalCount: 2, branches: Object.entries(refs.branches).map(([branchName, headCommitId]) => ({
    branchName, headCommitId, default: branchName === 'main', updatedAt: date, commitsAhead: 1, commitsBehind: 0,
  })) },
  '/path-rules/effective': { rules: [] },
  '/outline': { path: 'src/dispatch.ts', ref, commit: head, indexed: true, status: 'text',
    symbols: [{ name: 'DispatchEvent', kind: 'interface', line: 1 }, { name: 'dispatchEvent', kind: 'function', line: 7 }, { name: 'DeliveryPolicy', kind: 'interface', line: 11 }, { name: 'retryAfter', kind: 'function', line: 21 }] },
  '/findings': { findings: [], nextBefore: null },
  '/automation-runs': { runs: [] },
  '/automations': { automations: [] },
  '/compare': diff,
}

async function handle(req, res) {
  const { pathname, searchParams } = new URL(req.url, 'http://fixture');
  const send = (value, status = 200) => {
    res.writeHead(status, { 'Content-Type': 'application/json', 'Cache-Control': 'no-store' })
    res.end(JSON.stringify(value))
  }
  const redirect = (location, headers = {}) => { res.writeHead(302, { Location: location, ...headers }); res.end() }
  const body = async () => {
    const chunks = []
    for await (const chunk of req) chunks.push(chunk)
    return JSON.parse(Buffer.concat(chunks).toString() || '{}')
  }
  if (pathname === '/healthz') return send({ ready: true })
  if (pathname === '/auth/login') return redirect('/auth/callback?' + searchParams.toString())
  if (pathname === '/auth/callback') {
    const target = searchParams.get('return') ?? '/'
    const key = searchParams.get('fixture') ?? 'logged-in'
    return redirect(target.startsWith('/') && !target.startsWith('//') ? target : '/', {
      'Set-Cookie': `fr_session=${encodeURIComponent(key)}; Path=/; HttpOnly; SameSite=Lax`,
    })
  }
  if (pathname === '/auth/logout') return redirect('/login', { 'Set-Cookie': 'fr_session=; Path=/; Max-Age=0' })
  if (pathname === '/mcp' || pathname.startsWith('/.well-known/')) return send({ fixture: 'mcp namespace' })
  const cookie = /(?:^|; )fr_session=([^;]+)/.exec(req.headers.cookie ?? '')?.[1]
  if (!cookie) return send({ message: 'Sign in required' }, 401)
  if (req.method !== 'GET' && (req.headers['x-requested-with'] !== 'fullrepo' || !/^http:\/\/127\.0\.0\.1:517[35]$/.test(req.headers.origin ?? ''))) {
    return send({ message: 'CSRF check failed in fixture' }, 403)
  }
  const store = state(cookie)
  if (pathname === '/api/auth/self') return send(self)
  if (pathname === '/api/repositories') {
    if (req.method === 'POST') {
      const input = await body()
      const item = repository(10, input.name, input.name, input.description, input.privateRepo)
      store.repos.push(item)
      return send(item, 201)
    }
    return send(store.repos)
  }
  if (pathname === '/api/auth/tokens') {
    if (req.method === 'POST') {
      const input = await body()
      store.token = { ...initialToken, ...input, id: 2 }
      return send({ ...store.token, rawToken: 'synthetic-browser-test-token' }, 201)
    }
    return send([store.token])
  }
  if (pathname === '/api/auth/tokens/2' && req.method === 'DELETE') {
    store.token = { ...store.token, revoked: true }
    res.writeHead(204)
    return res.end()
  }

  const match = /^\/api\/repositories\/([^/]+)(\/.*)$/.exec(pathname)
  const repo = store.repos.find((item) => item.key === match?.[1])
  if (!repo) return send({ message: 'Repository not found' }, 404)
  const key = match[2]
  if (key === '/info') return send(repo)
  if (key === '/permissions/effective') {
    const readOnly = cookie === 'read-only'
    return send({ source: readOnly ? 'USER_REPO' : 'OWNER', tokenId: null, permissions: Object.fromEntries(names.map((name) => [`can${name}`, !readOnly || name === 'Read' || name === 'Pull'])) })
  }
  if (key === '/tree') {
    const path = searchParams.get('path') ?? ''
    return send({ repoKey: repo.key, commitId: head, ref: searchParams.get('ref'), path, entries: entries[path] ?? [] })
  }
  if (key.startsWith('/history/')) return send({ commits: [{ ...commit, commitId: head }] })
  if (key.startsWith('/content/')) {
    const file = decodeURIComponent(key.slice('/content/'.length))
    if (!Object.values(entries).some((directory) => directory.some((entry) => entry.path === file && entry.type === 'FILE'))) {
      return send({ message: 'File not found: ' + file }, 404)
    }
    res.writeHead(200, { 'Content-Type': 'application/octet-stream', 'X-Fullrepo-Commit': head })
    if (file === 'Dockerfile') return res.end('FROM node:22-slim\nWORKDIR /app\nCOPY . .\nRUN npm ci\nCMD ["npm", "start"]\n')
    if (file === 'package.json') return res.end('{"name":"orbit-api","scripts":{"test":"node --test"}}\n')
    if (file === 'tsconfig.json') return res.end('{"compilerOptions":{"strict":true,"target":"ES2022"}}\n')
    if (file === '.editorconfig') return res.end('root = true\n[*]\nindent_style = space\nindent_size = 2\n')
    if (file === 'docs/delivery.md') return res.end('# Event delivery\n\nDelivery retries keep the original event ID.\n')
    return res.end(file === 'README.md'
      ? '# Orbit API\n\nOrbit API receives, validates, and dispatches platform events.\n\n## Development\n\nRun `npm test` to check the delivery contract.'
      : file === 'src/transport.ts' ? Array.from({ length: 1600 }, (_, index) => `// Transport record ${index + 1}`).join('\n') : source)
  }
  if (key === '/rules') return send({ rules: [store.rule] })
  if (key === '/rules/branch_review' && req.method === 'PUT') {
    const input = await body()
    if (!input.config.branches.length) return send({ field: 'config.branches', message: 'Choose at least one branch' }, 400)
    store.rule = { ...initialRule, ...input, updatedAt: date, updatedBy: self.email }
    return send(store.rule)
  }
  if (key === '/pull-requests') {
    const status = searchParams.get('status')
    const pullRequests = !status || status === store.pull.status ? [store.pull] : []
    return send({ pullRequests, totalCount: pullRequests.length })
  }
  if (key === '/pull-requests/17') return send(store.pull)
  if (key === '/pull-requests/17/checks') return send({ mergeable: true, checks: [], approvals: { required: 0, valid: 0, approvers: [] } })
  if (key === '/pull-requests/17/close' && req.method === 'POST') {
    store.pull = { ...store.pull, status: 'CLOSED', closedAt: date }
    return send(store.pull)
  }
  if (key === '/graph/impact') return send({ status: 'building', message: 'Indexing' }, 202)
  if (key === '/search') return send({ ref, index: { pending: 0, skipped: {} }, path: { items: [{ path: 'src/dispatch.ts' }] } })
  if (key === '/commits/' + head) return send(commit)
  if (key in data) return send(data[key])
  return send({ message: 'Fixture route has no response' }, 404)
}

createServer((req, res) => {
  void handle(req, res).catch(() => {
    res.writeHead(500, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ message: 'Fixture could not serve this request' }))
  })
}).listen(4190, '127.0.0.1')
