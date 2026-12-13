// Local contract fixture for the browser suite. The application never imports it.
import { createServer } from 'node:http'
import { readFileSync } from 'node:fs'

const browserShot = readFileSync(new URL('./assets/browser-shot.png', import.meta.url)).toString('base64')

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

// S2-S5 contract data: devices, tasks and checkpoints, in the shapes the Rust API answers with.
const hoursAgo = (hours) => new Date(Date.now() - hours * 3_600_000).toISOString()
const runner = (id, name, status, kind, host, version, seen) => ({
  id, name, status, host, version, createdAt: date, lastSeenAt: seen, connected: status === 'online',
  kind, isolation: kind === 'sandbox' ? { engine: 'rootless', runtime: 'runc', network: 'none' } : {}, profiles: [],
  projects: [], keyRotatedAt: null, pausedAt: status === 'paused' ? date : null, repositories: [repoKey],
})
const runners = [
  { ...runner('rnr_mac', 'sam-macbook', 'online', 'native', { os: 'macos', arch: 'aarch64' }, '0.4.0', hoursAgo(0)), profiles: ['native'],
    projects: [{ name: 'orbit', repository: repoKey, write: true, exec: true, pty: true, browser: true }, { name: 'notes', repository: null, write: false, exec: false, pty: false, browser: false }] },
  runner('rnr_build', 'build-linux-01', 'online', 'sandbox', { os: 'linux', arch: 'x86_64' }, '0.4.0', hoursAgo(0)),
  runner('rnr_lab', 'qa-lab', 'paused', 'sandbox', { os: 'linux', arch: 'x86_64' }, '0.3.2', hoursAgo(26)),
]
const author = (agent) => ({ actorKind: 'ai', agent, tokenId: 1 })
const brief = (id, taskRef, version, at, agent, branch, remaining, nextAction, changedFiles) => ({
  id, taskRef, version, createdAt: at, author: author(agent), branch, headCommit: head, workspaceId: 'wsp_7f3a91c2',
  changedFiles, executions: 1, summary: { remaining, nextAction },
})
const checkpointBriefs = [
  brief('ckp_1', 'ORB-142', 3, hoursAgo(0.6), 'Claude Code', 'ai/ORB-142', 2,
    'Run the delivery contract suite on build-linux-01, then open the pull request into main.', 4),
  brief('ckp_2', 'ORB-139', 1, hoursAgo(20), 'Codex', 'ai/ORB-139', 3,
    'Replace the polling loop in src/transport.ts with the queue consumer.', 2),
]
const tasks = [
  { taskRef: 'ORB-142', branch: 'ai/ORB-142', tokens: 2, activeTokens: 1, lastActivityAt: hoursAgo(0.6), finishStatus: null },
  { taskRef: 'ORB-139', branch: 'ai/ORB-139', tokens: 1, activeTokens: 1, lastActivityAt: hoursAgo(20), finishStatus: null },
  { taskRef: 'ORB-131', branch: 'ai/ORB-131', tokens: 1, activeTokens: 0, lastActivityAt: hoursAgo(72), finishStatus: 'done' },
  { taskRef: 'ORB-127', branch: 'ai/ORB-127', tokens: 1, activeTokens: 0, lastActivityAt: hoursAgo(130), finishStatus: 'failed' },
]
const checkpointDetail = {
  id: 'ckp_1', taskRef: 'ORB-142', version: 3, previousVersion: 2, createdAt: hoursAgo(0.6), expiresAt: '2027-03-13T10:00:00Z',
  author: author('Claude Code'),
  provenance: 'verified: recorded by the server at save time. summary: written by the AI client; the server checked only its size and secrets, not its truth. freshness: computed by the server now.',
  verified: {
    repository: { key: repoKey, defaultBranch: 'main', defaultHead: base },
    branch: { name: 'ai/ORB-142', head },
    workspace: { id: 'wsp_7f3a91c2', backend: 'sandbox', device: { name: 'build-linux-01', online: true }, changes: { state: 'captured', count: 4 } },
    executions: [{ id: 'exe_51d2', status: 'completed', command: 'npm test -- test/retry.test.ts' }],
  },
  summary: {
    objective: 'Retry failed deliveries with exponential backoff while keeping the original event ID, so consumers can deduplicate.',
    acceptanceCriteria: ['Retries stop after policy.maxAttempts', 'The delivery ID never changes between attempts', 'The contract suite passes'],
    completed: ['Added retryAfter() with doubling delay', 'Kept the original event ID on every attempt', 'Unit tests for the retry policy'],
    remaining: ['Run the delivery contract suite on the Linux runner', 'Open the pull request into main'],
    decisions: [{ decision: 'Backoff lives in dispatch.ts, not the transport', reason: 'The transport is shared with the console and must stay policy-free.' }],
    blockers: [],
    evidence: [{ label: 'Retry policy tests', ref: 'execution exe_51d2' }, { label: 'Head of the task branch', ref: head.slice(0, 12) }],
    nextAction: 'Run the delivery contract suite on build-linux-01, then open the pull request into main.',
  },
  freshness: {
    verdict: 'changed', checkedAt: hoursAgo(0), latestVersion: 3, superseded: false,
    branch: { name: 'ai/ORB-142', status: 'unchanged', commitsSince: 0, commits: [] },
    defaultBranch: { name: 'main', moved: false }, workspace: { id: 'wsp_7f3a91c2', compared: 'checkpoint', changes: 'same' },
    executions: [
      { id: 'exe_51d2', status: 'completed', checkpointStatus: 'completed', startedAfterCheckpoint: false, advice: 'Finished before the checkpoint: read its result, do not run it again unless the code changed.' },
      { id: 'exe_9c11', status: 'running', checkpointStatus: null, startedAfterCheckpoint: true, advice: 'Still running: follow it with get_execution or get_execution_logs; do not start it again.' },
    ],
    warnings: ['exe_9c11 started after the checkpoint and is still running: another client may be working in this workspace'],
    guidance: ['After your next milestone, save_checkpoint with expectedVersion 3.'],
  },
}
const stats = {
  period: { from: '2026-11-14', to: '2026-12-13' }, generatedAt: date,
  commits: { total: 48, human: 29, ai: 19, branches: [] },
  pulls: { opened: 7, merged: 5, closed: 1, openNow: 1 },
  findings: { new: 6, bySeverity: {}, byCategory: {}, closed: { fixed: 3, dismissed: 1, false_positive: 0 }, openNow: 2, blockingNow: 0 },
  docs: { updated: 3, flaggedOutdated: 0, outdatedNow: 0 },
  tasks: { started: 4, finished: { done: 1, failed: 1, cancelled: 0 } },
  blocked: { total: 0, byReason: [] },
}

const workspaceRow = (id, repo, status, backend, runnerName, runnerId, branch, created, extra = {}) => ({
  id, status, profile: backend === 'native' ? 'native' : 'default', backend, project: backend === 'native' ? 'orbit' : null,
  runner: { id: runnerId, name: runnerName, status: 'online' }, limits: null, error: null, network: 'none',
  source: { ref: branch, branch, commit: head, files: 412, bytes: 1830400 }, createdAt: created, expiresAt: hoursAgo(-2),
  repository: repo, runnerAllowed: true, byTaskToken: true, finishedAt: null, ...extra,
})
const workspaces = [
  workspaceRow('wsp_7f3a91c2', repoKey, 'ready', 'sandbox', 'build-linux-01', 'rnr_build', 'ai/ORB-142', hoursAgo(1.2)),
  workspaceRow('wsp_2b81d0e4', repoKey, 'ready', 'native', 'sam-macbook', 'rnr_mac', 'ai/ORB-139', hoursAgo(20)),
  workspaceRow('wsp_5e17ab90', repoKey, 'ready', 'native', 'old-laptop', 'rnr_old', 'ai/ORB-150', hoursAgo(30), { runner: { id: 'rnr_old', name: 'old-laptop', status: 'offline' } }),
  workspaceRow('wsp_c90e55a1', 'console', 'destroyed', 'sandbox', 'build-linux-01', 'rnr_build', 'ai/CON-12', hoursAgo(50), { finishedAt: hoursAgo(48) }),
]
const executionRow = (id, workspaceId, repo, command, status, exitCode, durationMs, created, extra = {}) => ({
  id, workspaceId, status, exitCode, command, error: null, durationMs, logBytes: 18234, logTruncated: false, cancelRequested: false,
  workingDirectory: null, network: 'none', envNames: ['CI'], networkUsage: null, pty: false, recovered: false, outputOnDevice: null,
  createdAt: created, finishedAt: status === 'running' ? null : hoursAgo(0.1), repository: repo, backend: 'sandbox',
  runner: { id: 'rnr_build', status: 'online' }, ...extra,
})
const executions = [
  executionRow('exe_9c11', 'wsp_7f3a91c2', repoKey, 'npm test -- --grep "delivery contract"', 'running', null, null, hoursAgo(0.05)),
  executionRow('exe_51d2', 'wsp_7f3a91c2', repoKey, 'npm test -- test/retry.test.ts', 'completed', 0, 8421, hoursAgo(0.7)),
  executionRow('exe_44a0', 'wsp_7f3a91c2', repoKey, 'npm run lint', 'completed', 1, 3120, hoursAgo(0.9)),
  executionRow('exe_pty1', 'wsp_2b81d0e4', repoKey, 'npm run dev', 'running', null, null, hoursAgo(0.02), { pty: true, backend: 'native', outputOnDevice: { stdout: true, stderr: true } }),
  executionRow('exe_lost', 'wsp_2b81d0e4', repoKey, 'npm run watch', 'lost', null, 600000, hoursAgo(5), { pty: true, backend: 'native', error: 'The device disconnected and the command could not be recovered' }),
  executionRow('exe_3e7b', 'wsp_2b81d0e4', repoKey, 'cargo build --release', 'failed', null, 61200, hoursAgo(19), { error: 'The device went offline during the command' }),
]
const logEntries = [
  ['stdout', '> orbit-api@1.4.0 test\n> node --test test/retry.test.ts\n\n'],
  ['stdout', '▶ retryAfter\n  ✔ doubles the delay after each failed delivery (0.8ms)\n  ✔ stops after policy.maxAttempts (0.2ms)\n'],
  ['stdout', '  ✔ keeps the original event ID on every attempt (0.3ms)\n▶ retryAfter (2.1ms)\n\n'],
  ['stderr', '(node:4127) ExperimentalWarning: test runner coverage is experimental\n'],
  ['stdout', 'ℹ tests 3\nℹ suites 1\nℹ pass 3\nℹ fail 0\nℹ duration_ms 84.2\n'],
].map(([stream, text], index) => ({ seq: index + 1, stream, text }))
const version = { product: 'FullRepo', version: '0.4.0', commit: 'bdb65bc', runnerProtocol: 3, minimumClient: '0.3.0', downloads: true }
const artifact = (name, component, os, arch, size, agent) => ({ name, component, os, arch, size, agent, sha256: 'e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855', url: `/api/downloads/0.4.0/${name}` })
const downloads = {
  product: 'FullRepo', server: version, latest: { stable: '0.4.0', beta: null },
  releases: [
    { schema: 1, product: 'FullRepo', version: '0.4.0', channel: 'stable', commit: 'bdb65bc', publishedAt: '2026-12-12T09:00:00Z',
      notes: 'Development checkpoints and cross-client handoff: `save_checkpoint`, `get_checkpoint` and `list_checkpoints`.',
      compatibility: { minimumServer: '0.4.0' },
      artifacts: [artifact('fr-0.4.0-macos-arm64.tar.gz', 'cli', 'macos', 'arm64', 6930112, true), artifact('fr-0.4.0-linux-x86_64.tar.gz', 'cli', 'linux', 'x86_64', 7340032, true), artifact('fullrepo-0.4.0.vsix', 'vscode', 'any', 'any', 412000)] },
    { schema: 1, product: 'FullRepo', version: '0.3.2', channel: 'stable', publishedAt: '2026-12-05T09:00:00Z', compatibility: {},
      artifacts: [artifact('fr-0.3.2-macos-arm64.tar.gz', 'cli', 'macos', 'arm64', 6810112, true)] },
  ],
}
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
  '/docs': { pages: [] },
  '/context': { sections: [] },
  '/audit': { events: [], nextBefore: null },
  '/audit/summary': { since: date, total: 0, ai: 0, blocked: 0, agents: [] },
  '/findings': { findings: [], nextBefore: null },
  '/findings/stats': { agents: [] },
  '/releases': [],
  '/path-rules/effective': { default: 'write', rules: [] },
  '/path-rules': { rules: [] },
  '/tokens': { tokens: [] },
  '/task-tokens': { tokens: [] },
  '/webhooks': { webhooks: [] },
  '/settings': { releaseEnabled: false, taskRequired: false, autoIncrement: false, enforceSemanticVersioning: false },
  '/automation-runs': { runs: [] },
  '/automations': { automations: [] },
  '/automations/templates': { templates: [] },
  '/compare': diff,
}

const files = new Set(Object.values(entries).flatMap((directory) =>
  directory.filter((entry) => entry.type === 'FILE').map((entry) => entry.path),
))
const symbols = [
  { path: 'src/dispatch.ts', name: 'DispatchEvent', kind: 'interface', line: 1, endLine: 5 },
  { path: 'src/dispatch.ts', name: 'dispatchEvent', kind: 'function', line: 7, endLine: 9 },
  { path: 'src/dispatch.ts', name: 'DeliveryPolicy', kind: 'interface', line: 11, endLine: 14 },
  { path: 'src/dispatch.ts', name: 'retryAfter', kind: 'function', line: 21, endLine: 29 },
]

function fileText(file) {
  switch (file) {
    case 'Dockerfile': return 'FROM node:22-slim\nWORKDIR /app\nCOPY . .\nRUN npm ci\nCMD ["npm", "start"]\n'
    case 'package.json': return '{"name":"orbit-api","scripts":{"test":"node --test"}}\n'
    case 'tsconfig.json': return '{"compilerOptions":{"strict":true,"target":"ES2022"}}\n'
    case '.editorconfig': return 'root = true\n[*]\nindent_style = space\nindent_size = 2\n'
    case 'docs/delivery.md': return '# Event delivery\n\nDelivery retries keep the original event ID.\n'
    case 'README.md': return '# Orbit API\n\nOrbit API receives, validates, and dispatches platform events.\n\n## Development\n\nRun `npm test` to check the delivery contract.'
    case 'src/transport.ts': return Array.from({ length: 1600 }, (_, index) => `// Transport record ${index + 1}`).join('\n')
    default: return source
  }
}

const open = (workspace) => ['creating', 'ready', 'destroying'].includes(workspace.status)
function listWorkspaces(params, repo) {
  const status = params.get('status')
  const runnerId = params.get('runnerId')
  return workspaces.filter((item) => (!repo || item.repository === repo) && (!runnerId || item.runner.id === runnerId)
    && (!status || (status === 'open' ? open(item) : status === 'closed' ? !open(item) : item.status === status)))
}
function listExecutions(params, repo) {
  const status = params.get('status')
  const workspace = params.get('workspaceId')
  return executions.filter((item) => (!repo || item.repository === repo) && (!workspace || item.workspaceId === workspace)
    && (!status || (status === 'active' ? item.status === 'running' : status === 'finished' ? item.status !== 'running' : item.status === status)))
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
  if (pathname === '/api/runners') return send({ runners })
  const runnerRepos = /^\/api\/runners\/([^/]+)\/repositories$/.exec(pathname)
  if (runnerRepos && req.method === 'PUT') {
    const input = await body()
    return send({ id: runnerRepos[1], repositories: input.repositories })
  }
  if (pathname === '/api/runners/enrollments' && req.method === 'POST') {
    const input = await body()
    if (!input.name || !input.repositories?.length) return send({ error: 'invalid_request', message: 'name: Use 1-100 characters' }, 400)
    return send({ enrollToken: 'fre_synthetic-enrollment-token', name: input.name, expiresAt: hoursAgo(-0.25) }, 201)
  }
  if (pathname === '/api/version') return send(version)
  if (pathname === '/api/downloads') return send(downloads)
  if (pathname === '/api/workspaces') return send({ workspaces: listWorkspaces(searchParams), nextBefore: null })
  if (pathname === '/api/executions') return send({ executions: listExecutions(searchParams), nextBefore: null })
  if (pathname === '/api/task-integrations' && req.method === 'GET') return send([])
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
  if (req.method === 'GET' && (key.startsWith('/content/') || key.startsWith('/blame/'))) {
    const file = decodeURIComponent(key.slice(key.indexOf('/', 1) + 1))
    if (!files.has(file)) return send({ message: 'File not found: ' + file }, 404)
    const text = fileText(file)
    if (key.startsWith('/blame/')) {
      const lines = text.split('\n').map((content, index) => ({
        lineNumber: index + 1, commitId: head, commitMessage: commit.message,
        timestamp: date, authorName: self.displayName, authorUid: self.userUid, content,
      }))
      return send({
        filePath: file, repoKey: repo.key, commitId: head, branch: searchParams.get('ref'),
        lines, totalLines: lines.length, uniqueCommits: 1, uniqueAuthors: 1, binary: false,
      })
    }
    res.writeHead(200, { 'Content-Type': 'application/octet-stream', 'X-Fullrepo-Commit': head })
    return res.end(text)
  }
  if (key === '/outline' && req.method === 'GET') {
    const path = searchParams.get('path')
    return send({ path, ref: searchParams.get('ref') ?? ref, commit: head, indexed: true, status: 'text', symbols: symbols.filter((symbol) => symbol.path === path) })
  }
  if (req.method === 'GET' && ['/graph/map', '/graph/file', '/graph/symbol'].includes(key)) {
    const path = searchParams.get('path') ?? ''
    const currentRef = searchParams.get('ref') ?? ref
    const coverage = { files: files.size, analyzed: 1, pending: 0, unsupported: files.size - 1, truncated: 0, languages: ['typescript'], graph: 'ready' }
    const graph = { commit: refs.branches[currentRef] ?? head, ref: currentRef, status: 'ready', coverage, truncated: {} }
    const fileSymbols = symbols.filter((symbol) => symbol.path === path)
    if (key === '/graph/map') {
      const dirs = Object.entries(entries)
        .filter(([dir]) => !path || dir === path || dir.startsWith(path + '/'))
        .map(([dir, directory]) => {
          const count = directory.filter((entry) => entry.type === 'FILE').length
          const hasSource = dir === 'src'
          return { path: dir, files: count, unanalyzed: count - Number(hasSource), languages: hasSource ? { typescript: 1 } : {},
            symbols: hasSource ? symbols.length : 0, exported: hasSource ? symbols.map((symbol) => symbol.name) : [],
            entryPoints: hasSource ? ['src/dispatch.ts'] : [] }
        })
      return send({ ...graph, dirs, dirDeps: [] })
    }
    if (key === '/graph/symbol') {
      const definition = fileSymbols.find(({ name }) => name === searchParams.get('name'))
      if (!definition) return send({ message: 'Symbol not found' }, 404)
      return send({ ...graph, definition, references: [], ambiguous: { count: 0 } })
    }
    return send({ ...graph, path, lang: path.endsWith('.ts') ? 'typescript' : null,
      analyzed: fileSymbols.length > 0, symbols: fileSymbols, imports: [], uses: [], usedBy: [], ambiguous: [], dynamic: [] })
  }
  if (key === '/permissions' && req.method === 'GET') {
    return send([{ repoKey: repo.key, userUid: self.userUid, userEmail: self.email, owner: true,
      ...Object.fromEntries(names.map((name) => [`can${name}`, true])) }])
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
    const pullRequests = repo.key === repoKey && (!status || status === store.pull.status) ? [store.pull] : []
    return send({ pullRequests, totalCount: pullRequests.length })
  }
  if (key === '/pull-requests/17') return send(store.pull)
  if (key === '/pull-requests/17/checks') return send({ mergeable: true, checks: [], approvals: { required: 0, valid: 0, approvers: [] } })
  if (key === '/pull-requests/17/close' && req.method === 'POST') {
    store.pull = { ...store.pull, status: 'CLOSED', closedAt: date }
    return send(store.pull)
  }
  if (repo.key === repoKey && key === '/tasks') return send({ tasks, nextBefore: null })
  if (repo.key === repoKey && key === '/tasks/ORB-142') return send({
    taskRef: 'ORB-142', branch: 'ai/ORB-142', branchHead: head, defaultBranch: 'main', tokens: [],
    changes: { baseCommitId: base, headCommitId: head, files: [{ path: 'src/dispatch.ts', change: 'MODIFIED' }, { path: 'test/retry.test.ts', change: 'ADDED' }], truncated: false },
    blocked: [], findings: [], pulls: [], reports: [], checkpoint: { id: 'ckp_1', version: 3, createdAt: checkpointDetail.createdAt },
  })
  if (key === '/tasks') return send({ tasks: [], nextBefore: null })
  if (key === '/checkpoints') {
    const taskRef = searchParams.get('taskRef')
    const list = repo.key !== repoKey ? [] : taskRef ? [3, 2, 1].map((version) => ({ ...checkpointBriefs[0], version })) : checkpointBriefs
    return send({ taskRef, provenance: checkpointDetail.provenance, checkpoints: list, nextBefore: null, more: false })
  }
  if (repo.key === repoKey && key === '/checkpoints/ORB-142') {
    const version = Number(searchParams.get('version') ?? 3)
    const summary = version === 3 ? checkpointDetail.summary : {
      ...checkpointDetail.summary,
      completed: checkpointDetail.summary.completed.slice(0, version),
      remaining: ['Keep the original event ID on every attempt', ...checkpointDetail.summary.remaining],
      nextAction: version === 2 ? 'Make every retry keep the original event ID, then add unit tests.' : 'Add exponential backoff to dispatch retries.',
    }
    return send({ ...checkpointDetail, version, previousVersion: version > 1 ? version - 1 : null, summary,
      freshness: { ...checkpointDetail.freshness, superseded: version < 3 } })
  }
  if (key === '/stats') return send(stats)
  if (key === '/workspaces' && req.method === 'GET') return send({ workspaces: listWorkspaces(searchParams, repo.key), nextBefore: null })
  if (key === '/executions' && req.method === 'GET') return send({ executions: listExecutions(searchParams, repo.key), nextBefore: null })
  const workspaceMatch = /^\/workspaces\/([^/]+)(\/changes)?$/.exec(key)
  if (workspaceMatch) {
    const found = workspaces.find((item) => item.id === workspaceMatch[1] && item.repository === repo.key)
    if (!found) return send({ error: 'workspace_not_found', message: 'Workspace not found' }, 404)
    if (workspaceMatch[2]) return send({ workspaceId: found.id, base: { commit: head, branch: found.source.branch }, counts: { added: 1, modified: 2, deleted: 0 },
      changes: [{ path: 'src/dispatch.ts', status: 'modified' }, { path: 'src/transport.ts', status: 'modified' }, { path: 'test/retry.test.ts', status: 'added' }], truncated: false, unsupported: [] })
    return send({ ...found, executions: executions.filter((item) => item.workspaceId === found.id) })
  }
  const filesMatch = /^\/workspaces\/([^/]+)\/(tree|files|destroy)$/.exec(key)
  if (filesMatch) {
    if (filesMatch[2] === 'destroy' && req.method === 'POST') return send({ id: filesMatch[1], status: 'destroying' })
    const path = searchParams.get('path') ?? ''
    if (filesMatch[2] === 'tree') {
      const listing = path === '' ? [['src', 'dir'], ['test', 'dir'], ['package.json', 'file', 61]] : path === 'src'
        ? [['src/dispatch.ts', 'file', 610], ['src/transport.ts', 'file', 2048]] : [['test/retry.test.ts', 'file', 412]]
      return send({ path, entries: listing.map(([entry, type, size]) => ({ path: entry, type, size })), truncated: false })
    }
    if (filesMatch[2] === 'files') return send({ path, size: 610, hash: 'c0ffee', binary: false, content: files.has(path) ? fileText(path) : '{"name":"orbit-api"}\n' })
  }
  const browserMatch = /^\/workspaces\/([^/]+)\/browser\/([a-z]+)$/.exec(key)
  if (browserMatch && req.method === 'POST') {
    const input = await body()
    const op = browserMatch[2]
    if (op === 'navigate' && String(input.url ?? '').includes('/offline')) {
      return send({ error: 'runner_offline', message: 'The runner is not connected' }, 409)
    }
    if (op === 'navigate' && input.url && !/^https?:\/\/(localhost|127\.0\.0\.1)(:\d+)?\//.test(input.url)) {
      return send({ error: 'origin_not_allowed', message: 'Only loopback addresses (localhost, 127.0.0.1, [::1]) and origins the device owner allowed (fr agent share --browser-origin) can be opened' }, 403)
    }
    const page = { url: input.url ?? 'http://localhost:3000/retries', title: 'Orbit Console · Delivery retries', engine: 'chromium',
      viewport: { name: input.viewport ?? 'desktop', width: 960, height: 600, mobile: false } }
    if (op === 'navigate' || op === 'screenshot') return send({ ...page, status: 200, errors: 1, failed: 1,
      screenshot: { format: 'image/png', imageBytes: 33674, image: { mimeType: 'image/png', data: browserShot } } })
    if (op === 'console') return send({ ...page, entries: [
      { seq: 3, at: date, level: 'info', text: '[vite] connected.' },
      { seq: 7, at: date, level: 'error', text: 'Failed to load resource: the server responded with a status of 502 (Bad Gateway)', source: 'http://localhost:3000/api/retries:1' },
    ], more: false, nextAfter: 7 })
    if (op === 'network') return send({ ...page, entries: [
      { seq: 1, at: date, method: 'GET', url: 'http://localhost:3000/retries', type: 'document', status: 200, mimeType: 'text/html', ms: 38 },
      { seq: 4, at: date, method: 'GET', url: 'http://localhost:3000/assets/index-4f2a.js', type: 'script', status: 200, mimeType: 'text/javascript', ms: 12 },
      { seq: 6, at: date, method: 'GET', url: 'http://localhost:3000/api/retries?window=1h', type: 'fetch', status: 502, mimeType: 'application/json', ms: 211 },
    ], more: false, nextAfter: 6 })
    if (op === 'inspect') return send({ ...page, mode: 'aria', truncated: false, text: '- banner:\n  - text: Orbit Console\n- main:\n  - heading "Delivery retries" [level=1]\n  - table:\n    - row "evt_66c4 user.updated 4 failed"' })
    if (op === 'close') return send({ closed: true })
  }
  const ptyMatch = /^\/executions\/([^/]+)\/(input|output)$/.exec(key)
  if (ptyMatch) {
    if (ptyMatch[2] === 'input' && req.method === 'POST') return send({ accepted: true, ...(await body()) }, 202)
    const text = 'VITE v6.0.0  ready in 412 ms\n\n  ➜  Local:   http://localhost:5173/\n'
    return send({ executionId: ptyMatch[1], stream: searchParams.get('stream') ?? 'stdout', offset: 0, length: text.length, size: text.length, eof: true, complete: false, dropped: 0, encoding: 'text', text, status: 'running' })
  }
  const executionMatch = /^\/executions\/([^/]+)(\/logs)?$/.exec(key)
  if (executionMatch) {
    const found = executions.find((item) => item.id === executionMatch[1] && item.repository === repo.key)
    if (!found) return send({ error: 'execution_not_found', message: 'Execution not found' }, 404)
    if (executionMatch[2]) {
      const after = Number(searchParams.get('after') ?? 0)
      const entries = logEntries.filter((entry) => entry.seq > after)
      return send({ executionId: found.id, status: found.status, exitCode: found.exitCode, entries, nextAfter: entries.length ? entries.at(-1).seq : after, truncated: false })
    }
    return send({ ...found, logTail: logEntries.map((entry) => entry.text).join('') })
  }
  if (key === '/graph/impact') return send({ status: 'building', message: 'Indexing' }, 202)
  if (key === '/search') return send({ ref, index: { pending: 0, skipped: {} }, path: { items: [{ path: 'src/dispatch.ts' }] } })
  if (req.method === 'GET') {
    if (key === '/commits/' + head) return send(commit)
    if (key === '/commits/' + base) return send({ ...commit, id: base, parent: null, branch: 'main', message: diff.baseCommitMessage })
    if (key === `/commits/${head}/diff` || key === `/commits/${base}/diff`) return send(diff)
    if (Object.hasOwn(data, key)) return send(data[key])
  }
  return send({ message: 'Fixture route has no response' }, 404)
}

createServer((req, res) => {
  void handle(req, res).catch(() => {
    res.writeHead(500, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ message: 'Fixture could not serve this request' }))
  })
}).listen(4190, '127.0.0.1')
