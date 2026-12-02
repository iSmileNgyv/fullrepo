// Single typed client for the FullRepo HTTP API (see contract-tests/API.md).
// Auth is cookie based (server-side BFF session); every request carries the
// CSRF-style header. If the auth mechanism changes, only this file changes.

export class ApiError extends Error {
  status: number
  code: string
  body: unknown
  constructor(status: number, code: string, message: string, body?: unknown) {
    super(message)
    this.status = status
    this.code = code
    this.body = body
  }
}

// ---------------------------------------------------------------- types

export interface Self {
  userId?: number
  userUid: string
  email: string
  displayName?: string | null
  isAdmin?: boolean
  tokenId?: number | null
}

export interface RepositoryInfo {
  id: number
  key: string
  name: string
  description: string | null
  privateRepo: boolean
  versioningMode: string
  defaultBranch: string
  releaseEnabled: boolean
  ownerUid: string
  createdAt: string
  updatedAt: string | null
}

export interface Permissions {
  canRead: boolean
  canPull: boolean
  canPush: boolean
  canCreateBranch: boolean
  canDeleteBranch: boolean
  canMerge: boolean
  canCreateTag: boolean
  canDeleteTag: boolean
  canManageRepo: boolean
  canBypassTaskPolicy: boolean
}

export interface EffectivePermission {
  source: 'OWNER' | 'USER_REPO' | 'TOKEN_OVERRIDE'
  tokenId: number | null
  permissions: Permissions
}

export interface Refs {
  defaultBranch: string
  branches: Record<string, string>
  tags: Record<string, string>
}

export interface TreeEntry {
  name: string
  path: string
  type: 'DIR' | 'FILE'
  blobHash: string | null
  url: string | null
}

export interface Tree {
  repoKey: string
  ref: string
  commitId: string | null
  path: string
  entries: TreeEntry[]
}

export interface CommitSnapshot {
  id: string
  parent: string | null
  mergeParent: string | null
  authorUid: string | null
  branch: string | null
  message: string | null
  timestamp: string | null
  files: Record<string, string>
  fileEntries?: { path: string; blobHash: string; url: string }[] | null
}

export interface CommitHistory {
  commits: CommitSnapshot[]
  hasMore: boolean
}

export interface Branch {
  branchName: string
  headCommitId: string | null
  default: boolean
  updatedAt: string | null
  commitsAhead: number | null
  commitsBehind: number | null
}

export interface BranchList {
  branches: Branch[]
  defaultBranch: string
  totalCount: number
}

export interface FileDiff {
  oldPath: string | null
  newPath: string | null
  changeType: 'ADDED' | 'MODIFIED' | 'DELETED' | 'RENAMED' | 'COPIED'
  oldBlobHash: string | null
  newBlobHash: string | null
  linesAdded: number | null
  linesDeleted: number | null
  totalChanges: number | null
  patch: string | null
  binary: boolean
}

export interface Diff {
  baseCommitId: string | null
  headCommitId: string
  baseCommitMessage: string | null
  headCommitMessage: string | null
  files: FileDiff[]
  stats: {
    filesChanged: number
    filesAdded: number
    filesModified: number
    filesDeleted: number
    totalLinesAdded: number
    totalLinesDeleted: number
    totalChanges: number
  }
  identical: boolean
}

export interface FileHistory {
  filePath: string
  repoKey: string
  totalCommits: number
  commits: {
    commitId: string
    message: string | null
    authorUid: string | null
    timestamp: string | null
    branch: string | null
    changeType: string
    oldPath: string | null
    newPath: string | null
    blobHash: string | null
    linesAdded: number | null
    linesDeleted: number | null
    createdAt: string
  }[]
  exists: boolean
  currentBlobHash: string | null
}

export interface Blame {
  filePath: string
  repoKey: string
  commitId: string
  branch: string | null
  totalLines: number
  lines: {
    lineNumber: number
    commitId: string
    commitMessage: string | null
    authorUid: string | null
    timestamp: string | null
    content: string
  }[]
  binary: boolean
  uniqueCommits: number
  uniqueAuthors: number
}

export interface Release {
  id: number
  version: string
  versionType: string | null
  message: string | null
  snapshotCommitId: string
  createdBy: string | null
  createdAt: string
  tasks: { jiraIssueKey: string; jiraIssueType: string; versionType: string }[]
}

export interface FileContent {
  commitId: string | null
  blobId: string | null
  bytes: ArrayBuffer
}

export interface CreateRepository {
  name: string
  description?: string
  privateRepo: boolean
  defaultBranch?: string
}

// ---------------------------------------------------------------- transport

const HEADERS = { 'X-Requested-With': 'fullrepo' }

function currentPath(): string {
  return window.location.pathname + window.location.search
}

export function loginUrl(returnTo: string = currentPath()): string {
  return `/login?return=${encodeURIComponent(returnTo)}`
}

/** Full-page navigation to the BFF login endpoint. */
export function startLogin(returnTo: string = '/'): void {
  window.location.assign(`/auth/login?return=${encodeURIComponent(returnTo)}`)
}

const SIGN_IN_ATTEMPT = 'fullrepo.signInAttempt'

/**
 * Unauthenticated: go straight to ISO sign-in and come back to the current page.
 * If we were just sent there and still have no session, stop on /login instead of looping.
 */
function redirectToSignIn(): void {
  let recent = false
  try {
    recent = Date.now() - Number(sessionStorage.getItem(SIGN_IN_ATTEMPT) ?? 0) < 15_000
    sessionStorage.setItem(SIGN_IN_ATTEMPT, String(Date.now()))
  } catch {
    /* storage unavailable: sign in directly */
  }
  if (recent) window.location.assign(loginUrl())
  else startLogin(currentPath())
}

export function logoutUrl(): string {
  return '/auth/logout'
}

async function send(path: string, init: RequestInit = {}): Promise<Response> {
  const response = await fetch(path, {
    ...init,
    credentials: 'include',
    headers: { ...HEADERS, Accept: 'application/json', ...(init.headers ?? {}) },
  })
  if (response.ok) return response
  let body: unknown = null
  try {
    body = await response.json()
  } catch {
    /* non-JSON error body */
  }
  const b = (body ?? {}) as Record<string, unknown>
  const code = String(b.errorCode ?? b.error ?? response.status)
  const message = String(b.message ?? response.statusText ?? 'Request failed')
  if (response.status === 401 && !window.location.pathname.startsWith('/login')) {
    redirectToSignIn()
  }
  throw new ApiError(response.status, code, message, body)
}

async function json<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await send(path, init)
  return (await response.json()) as T
}

function post<T>(path: string, body: unknown): Promise<T> {
  return json<T>(path, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  })
}

/** Encode every segment of a slash separated path (slashes stay literal). */
export function encodePath(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/')
}

function qs(params: Record<string, string | number | boolean | undefined | null>): string {
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== '') p.set(k, String(v))
  }
  const s = p.toString()
  return s ? `?${s}` : ''
}

const repoBase = (key: string) => `/api/repositories/${encodeURIComponent(key)}`

// ---------------------------------------------------------------- endpoints

export const api = {
  self: () => json<Self>('/api/auth/self'),

  repositories: () => json<RepositoryInfo[]>('/api/repositories'),
  createRepository: (body: CreateRepository) =>
    post<RepositoryInfo>('/api/repositories', { ...body, versioningMode: 'project' }),
  repository: (key: string) => json<RepositoryInfo>(`${repoBase(key)}/info`),
  effectivePermissions: (key: string) =>
    json<EffectivePermission>(`${repoBase(key)}/permissions/effective`),
  refs: (key: string) => json<Refs>(`${repoBase(key)}/sync/refs`),

  tree: (key: string, ref: string, path: string) =>
    json<Tree>(`${repoBase(key)}/tree${qs({ ref, path })}`),
  commits: (key: string, branch: string, limit = 30, fromCommit?: string) =>
    json<CommitHistory>(`${repoBase(key)}/commits${qs({ branch, limit, fromCommit })}`),
  commit: (key: string, id: string) =>
    json<CommitSnapshot>(`${repoBase(key)}/commits/${encodeURIComponent(id)}`),
  commitDiff: (key: string, id: string) =>
    json<Diff>(`${repoBase(key)}/commits/${encodeURIComponent(id)}/diff${qs({ patch: true })}`),
  compare: (key: string, base: string, head: string) =>
    json<Diff>(`${repoBase(key)}/compare${qs({ base, head, patch: true })}`),
  history: (key: string, path: string, ref: string, limit = 100) =>
    json<FileHistory>(`${repoBase(key)}/history/${encodePath(path)}${qs({ ref, limit })}`),
  blame: (key: string, path: string, ref: string) =>
    json<Blame>(`${repoBase(key)}/blame/${encodePath(path)}${qs({ ref })}`),
  branches: (key: string) => json<BranchList>(`${repoBase(key)}/branches`),
  releases: (key: string) => json<Release[]>(`${repoBase(key)}/releases`),

  async content(key: string, path: string, ref: string): Promise<FileContent> {
    const response = await send(`${repoBase(key)}/content/${encodePath(path)}${qs({ ref })}`, {
      headers: { Accept: '*/*' },
    })
    return {
      commitId: response.headers.get('X-Fullrepo-Commit'),
      blobId: response.headers.get('X-Fullrepo-Blob'),
      bytes: await response.arrayBuffer(),
    }
  },
}

/** Link for the Raw button (browser navigation, cookie authenticated). */
export function rawUrl(key: string, path: string, ref: string): string {
  return `${repoBase(key)}/content/${encodePath(path)}${qs({ ref })}`
}
