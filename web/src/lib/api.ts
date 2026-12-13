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
  authorName?: string | null
  authorEmail?: string | null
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

export type PullStatus = 'OPEN' | 'CLOSED' | 'MERGED'

export interface PullRequest {
  id: number
  title: string
  description: string | null
  status: PullStatus
  sourceBranch: string
  targetBranch: string
  sourceHeadCommitId: string | null
  targetHeadCommitId: string | null
  mergeCommitId: string | null
  createdBy: string
  mergedBy: string | null
  createdAt: string
  updatedAt: string
  closedAt: string | null
  mergedAt: string | null
}

export interface PullRequestList {
  pullRequests: PullRequest[]
  totalCount: number
}

interface RuleConfigs {
  blocked_paths: { patterns: string[] }
  protected_paths: { patterns: string[]; branches: string[] }
  branch_review: { branches: string[]; approvals: number }
  secret_scan: { extraPatterns: string[] }
  commit_task_reference: { pattern: string; branches: string[] }
  ai_changes_human_approval: Record<string, never>
  findings_block_merge: { severities: FindingSeverity[] }
}

export type RuleKind = keyof RuleConfigs
export type RuleConfig = RuleConfigs[RuleKind]
export type RepositoryRule = {
  [Kind in RuleKind]: {
    kind: Kind
    enabled: boolean
    config: RuleConfigs[Kind]
    description: string
    updatedAt: string | null
    updatedBy: number | string | null
  }
}[RuleKind]

export interface RuleDetails {
  paths?: string[]
  commits?: string[]
  findings?: number[]
}

export interface RuleViolation extends RuleDetails {
  rule: RuleKind
  message: string
}

export function ruleViolations(error: unknown): RuleViolation[] {
  if (!(error instanceof ApiError) || error.status !== 403 || error.code !== 'rule_violation') return []
  const violations = (error.body as { violations?: RuleViolation[] } | null | undefined)?.violations
  return Array.isArray(violations) ? violations : []
}

export interface PullChecks {
  mergeable: boolean
  checks: { rule: RuleKind; passed: boolean; message: string; details: RuleDetails | null }[]
  approvals: {
    required: number
    valid: number
    approvers: { email: string; commitId: string; current: boolean }[]
  }
}

export interface MergeConflict {
  filePath: string
  baseBlob?: string | null
  targetBlob?: string | null
  sourceBlob?: string | null
  conflictType?: 'MODIFIED_MODIFIED' | 'DELETED_MODIFIED' | 'MODIFIED_DELETED' | 'ADDED_ADDED'
  description?: string
}

export interface MergeAnalysis {
  canAutoMerge: boolean
  canFastForward: boolean
  mergeBase: string | null
  commitsAhead: number
  commitsBehind: number
  conflicts: MergeConflict[]
  filesChangedInSource: number
  filesChangedInTarget: number
  summary: string
}

export type MergeStrategy = 'no-ff' | 'fast-forward' | 'squash' | 'rebase'

export interface PullCreate {
  title: string
  description?: string
  sourceBranch: string
  targetBranch?: string
}

export interface PullUpdate {
  title?: string
  description?: string
  targetBranch?: string
}

export interface PullMerge {
  message?: string
  strategy?: MergeStrategy
  autoResolve?: boolean
  dryRun?: boolean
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
    authorName?: string | null
    authorEmail?: string | null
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
    authorName?: string | null
    authorEmail?: string | null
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


export interface RepoUpdate {
  name?: string
  description?: string
  privateRepo?: boolean
  defaultBranch?: string
}

export interface RepoSettings {
  releaseEnabled: boolean
  taskRequired: boolean
  autoIncrement: boolean
  enforceSemanticVersioning: boolean
}

export interface Member extends Permissions {
  repoKey: string
  userUid: string | null
  userEmail: string
  owner: boolean
  pending?: boolean
}

export interface TaskIntegration {
  id: number
  type: 'JIRA' | 'GENERIC'
  name: string
  enabled: boolean
}

export const WEBHOOK_EVENTS = [
  'push',
  'branch.created',
  'branch.deleted',
  'tag.created',
  'release.created',
  'automation.run.pending',
  'automation.run.finished',
  'pull_request.opened',
  'pull_request.merged',
  'pull_request.closed',
  'file.added',
  'file.modified',
  'file.deleted',
  'file.moved',
] as const
export type WebhookEvent = (typeof WEBHOOK_EVENTS)[number]

export interface WebhookDelivery {
  id: number
  deliveryId: string
  event: string
  status: 'pending' | 'ok' | 'failed'
  attempts: number
  nextAttemptAt: string | null
  responseCode: number | null
  responseBody: string | null
  createdAt: string
  deliveredAt: string | null
  payload: unknown
}

export interface Webhook {
  id: number
  url: string
  events: WebhookEvent[]
  pathFilter: string | null
  branchFilter: string | null
  enabled: boolean
  hasSecret: boolean
  createdAt: string
  updatedAt: string | null
  lastDelivery: { id: number; status: WebhookDelivery['status']; responseCode: number | null; createdAt: string } | null
}

export interface WebhookInput {
  url?: string
  /** Write-only. Empty string clears the secret; omit to keep it. */
  secret?: string
  events?: WebhookEvent[]
  pathFilter?: string
  branchFilter?: string
  enabled?: boolean
}

export type PathAccess = 'read' | 'write'

export interface PathRule {
  id: number
  path: string
  access: PathAccess
  userUid: string | null
  userEmail: string | null
  tokenId: number | null
  tokenName: string | null
  createdAt: string
}

export interface PathRuleInput {
  path: string
  access: PathAccess
  userUid?: string
  email?: string
  tokenId?: number
}

export interface TaskTokenInput {
  name: string
  ttlMinutes: number
  writablePaths: string[]
  canMerge: boolean
  kind?: TokenKind
  agent?: string
  taskRef?: string
  from?: string
}

export type TokenKind = 'human' | 'ai'

export type TaskFinishStatus = 'done' | 'failed' | 'cancelled'

interface TaskTokenWorkspace {
  taskRef: string | null
  branch: string | null
  finishedAt: string | null
  finishStatus: TaskFinishStatus | null
}

export interface TaskToken extends TaskTokenWorkspace {
  id: number
  name: string
  ownerEmail: string
  prefix: string
  writablePaths: string[]
  canMerge: boolean
  createdAt: string
  expiresAt: string
  lastUsedAt: string | null
  revoked: boolean
  parentTokenId: number | null
  kind?: TokenKind
  agent?: string | null
}

export interface PersonalTokenInput {
  tokenName: string
  expiresInDays?: number
  kind?: TokenKind
  agent?: string
}

export interface PersonalToken {
  id: number
  tokenName: string
  tokenPrefix: string
  expiresAt: string | null
  createdAt: string
  lastUsedAt: string | null
  revoked: boolean
  kind: TokenKind
  agent: string | null
}

export interface CreatedPersonalToken extends PersonalToken {
  rawToken: string
}

export interface CreatedTaskToken extends TaskTokenWorkspace {
  id: number
  name: string
  token: string
  email: string
  expiresAt: string
  repoKey: string
  writablePaths: string[]
  canMerge: boolean
  kind?: TokenKind
  agent?: string | null
}

export interface FinishTaskTokenInput {
  status: TaskFinishStatus
  summary: string
}

export interface FinishedTaskToken {
  token: TaskToken
  report: { pageId: number; version: number }
}

export type TaskCursor = string | number

export interface TaskSummary {
  taskRef: string
  branch: string
  tokens: number
  activeTokens: number
  lastActivityAt: string | null
  finishStatus: TaskFinishStatus | null
}

export interface TaskList {
  tasks: TaskSummary[]
  nextBefore: TaskCursor | null
}

export interface TaskDetail {
  taskRef: string
  branch: string
  branchHead: string | null
  defaultBranch: string
  tokens: TaskToken[]
  changes: {
    baseCommitId: string | null
    headCommitId: string | null
    files: { path: string; change: string }[]
    truncated: boolean
  }
  blocked: AuditEvent[]
  findings: Finding[]
  pulls: Pick<PullRequest, 'id' | 'title' | 'status' | 'targetBranch'>[]
  reports: { pageId: number; title: string; version: number; updatedAt: string }[]
  /** The caller's own latest checkpoint for this task (S5). */
  checkpoint?: { id: number; version: number; createdAt: string } | null
}

export type AuditOutcome = 'allowed' | 'blocked' | 'failed'

export interface AuditEvent {
  id: number
  occurredAt: string
  actorKind: TokenKind
  agent: string | null
  userEmail: string | null
  tokenId: number | null
  tokenName: string | null
  tokenPrefix: string | null
  action: string
  target: string | null
  outcome: AuditOutcome
  reason: string | null
  details: Record<string, unknown> | null
}

export interface AuditPage {
  events: AuditEvent[]
  nextBefore: number | null
}

export interface AuditQuery {
  actor?: 'ai' | 'human'
  outcome?: AuditOutcome
  action?: string
  tokenId?: number
  before?: number
  limit?: number
}

export interface AuditAgentSummary {
  agent: string | null
  tokens: number
  events: number
  blocked: number
  lastSeenAt: string | null
}

export interface AuditSummary {
  since: string
  total: number
  ai: number
  blocked: number
  agents: AuditAgentSummary[]
}

export type FindingStatus = 'open' | 'confirmed' | 'dismissed' | 'false_positive' | 'fixed' | 'needs_recheck'
export type FindingSeverity = 'info' | 'low' | 'medium' | 'high' | 'critical'
export type FindingCategory = 'security' | 'bug' | 'performance' | 'quality' | 'documentation' | 'other'

export interface FindingActor {
  email: string | null
  actorKind: TokenKind | null
  agent: string | null
}

type FindingUser = FindingActor & { email: string; actorKind: TokenKind }

export interface Finding {
  id: number
  branch: string
  commitId: string
  pullId: number | null
  path: string
  lineStart: number | null
  lineEnd: number | null
  category: FindingCategory
  severity: FindingSeverity
  rule: string | null
  title: string
  description: string | null
  fingerprint: string
  status: FindingStatus
  statusReason: string | null
  statusChangedAt: string | null
  blocking: boolean
  createdAt: string
  createdBy: FindingUser & { tokenName: string | null }
  reporterCount: number
}

export interface FindingDetail extends Finding {
  reporters: (FindingUser & { commitId: string; createdAt: string })[]
  history: {
    fromStatus: FindingStatus | null
    toStatus: FindingStatus
    reason: string
    actor: FindingActor
    createdAt: string
  }[]
}

export interface FindingsQuery {
  status?: FindingStatus[]
  severity?: FindingSeverity[]
  category?: FindingCategory
  path?: string
  branch?: string
  pullId?: number
  agent?: string
  blocking?: boolean
  before?: number
  limit?: number
}

export interface FindingsResult {
  findings: Finding[]
  nextBefore: number | null
}

export interface FindingStats {
  agents: {
    agent: string | null
    actorKind: TokenKind
    reported: number
    confirmed: number
    falsePositive: number
    dismissed: number
    fixed: number
    open: number
    precision: number | null
  }[]
}

export interface RepoToken {
  id: number
  name: string
  ownerEmail: string
  prefix: string
  expiresAt: string | null
  revoked: boolean
}

export interface EffectivePathRules {
  default: PathAccess
  rules: { path: string; access: PathAccess }[]
}

/** Access the caller has to `path` under the effective path rules (longest matching rule wins). */
export function pathAccess(rules: EffectivePathRules | undefined, path: string): PathAccess {
  if (!rules) return 'write'
  let best = -1
  let access: PathAccess = rules.default
  for (const rule of rules.rules) {
    const rp = rule.path
    const hit = rp === '/' || rp === path || (rp.endsWith('/') && path.startsWith(rp))
    const weight = rp === '/' ? 0 : rp.length
    if (hit && weight > best) {
      best = weight
      access = rule.access
    }
  }
  return access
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
  // This is a Rust OAuth endpoint that must perform a full browser navigation.
  // eslint-disable-next-line @next/next/no-location-assign-relative-destination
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

function put<T>(path: string, body: unknown): Promise<T> {
  return json<T>(path, {
    method: 'PUT',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  })
}

function patch<T>(path: string, body: unknown): Promise<T> {
  return json<T>(path, {
    method: 'PATCH',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(body),
  })
}

/** Accepts either a bare array or an object wrapping it under `key`. */
function listOf<T>(data: T[] | Record<string, T[] | undefined>, key: string): T[] {
  return Array.isArray(data) ? data : (data[key] ?? [])
}

async function del(path: string): Promise<void> {
  await send(path, { method: 'DELETE' })
}

/** Encode every segment of a slash separated path (slashes stay literal). */
export function encodePath(path: string): string {
  return path.split('/').map(encodeURIComponent).join('/')
}

// ---------------------------------------------------------------- docs

export type DocSection = 'docs' | 'context' | 'reports'
export type ContextKind =
  | 'overview' | 'architecture' | 'business_rules' | 'coding_standards' | 'access_rules' | 'known_issues'

export interface DocActor {
  email: string | null
  actorKind: string | null
  agent: string | null
}

export interface DocPageSummary {
  id: number
  section: DocSection
  contextKind: ContextKind | null
  parentId: number | null
  slug: string
  title: string
  position: number
  version: number
  outdated: boolean
  outdatedReason: string | null
  outdatedAt: string | null
  archived: boolean
  createdAt: string
  updatedAt: string
  updatedBy: DocActor | null
}

export interface DocPage extends DocPageSummary {
  content: string
  paths: string[]
  stats: Stats | null
}


// ---- runners (S2/S3): devices that run workspaces for this user ----
export type RunnerStatus = 'online' | 'offline' | 'paused' | 'unsupported'

export interface RunnerHost {
  os?: string | null
  arch?: string | null
}

export interface Runner {
  id: string
  name: string
  status: RunnerStatus
  /** What the device reported when it enrolled (`runners.rs`): operating system and CPU architecture. */
  host: RunnerHost | null
  version: string | null
  createdAt: string
  lastSeenAt: string | null
  connected: boolean
  kind: 'native' | 'sandbox'
  isolation: { engine?: string; runtime?: string; network?: string }
  profiles: string[]
  projects: { name: string; repository: string | null; write: boolean; exec: boolean; pty: boolean; browser: boolean }[]
  keyRotatedAt: string | null
  pausedAt: string | null
  /** Present on the account-wide list only. */
  repositories?: string[]
}

// ---- checkpoints (S5): handoff state of one task, saved by an AI client ----
export interface CheckpointAuthor {
  actorKind: TokenKind | string
  agent: string | null
  tokenId: number | null
}

export interface CheckpointBrief {
  id: number
  taskRef: string
  version: number
  createdAt: string
  author: CheckpointAuthor
  branch: string | null
  headCommit: string | null
  workspaceId: string | null
  changedFiles: number | null
  executions: number
  /** Written by the AI client; the server checked only size and secrets. */
  summary: { remaining: number; nextAction: string }
}

export interface CheckpointList {
  taskRef: string | null
  provenance: string
  checkpoints: CheckpointBrief[]
  nextBefore: number | null
  more: boolean
}

export interface CheckpointSummary {
  objective: string
  acceptanceCriteria: string[]
  completed: string[]
  remaining: string[]
  decisions: { decision: string; reason: string }[]
  blockers: string[]
  evidence: { label: string; ref: string }[]
  nextAction: string
}

export type FreshnessVerdict = 'current' | 'changed' | 'unknown'

export interface CheckpointDetail {
  id: number
  taskRef: string
  version: number
  previousVersion: number | null
  createdAt: string
  expiresAt: string
  author: CheckpointAuthor
  provenance: string
  verified: Record<string, unknown>
  summary: CheckpointSummary
  freshness?: {
    verdict: FreshnessVerdict
    checkedAt: string
    latestVersion: number
    superseded: boolean
    branch?: { status: string; commitsSince?: number } | null
    defaultBranch?: { moved?: boolean } | null
    workspace?: { changes: string; reason?: string } | null
    warnings?: string[]
  }
}


// ---- workspaces and executions (S3): the caller's own, newest first ----
export type WorkspaceStatus = 'creating' | 'ready' | 'failed' | 'destroying' | 'destroyed' | 'expired'

export interface Workspace {
  id: string
  status: WorkspaceStatus
  profile: string
  backend: 'native' | 'sandbox'
  project: string | null
  runner: { id: string; name: string; status: 'online' | 'offline' }
  limits: Record<string, unknown> | null
  error: string | null
  network: string
  source: { ref: string | null; branch: string | null; commit: string | null; files?: number | null; bytes?: number | null }
  createdAt: string
  expiresAt: string
  /** On lists. */
  repository?: string
  runnerAllowed?: boolean
  byTaskToken?: boolean
  finishedAt?: string | null
  /** On a single read: the latest 10. */
  executions?: Execution[]
}

export type ExecutionStatus = 'running' | 'completed' | 'failed' | 'timed_out' | 'cancelled' | 'lost'

export interface Execution {
  id: string
  workspaceId: string
  status: ExecutionStatus
  exitCode: number | null
  command: string
  error: string | null
  durationMs: number | null
  logBytes: number
  logTruncated: boolean
  cancelRequested: boolean
  workingDirectory: string | null
  network: string
  envNames: string[] | null
  pty: boolean
  recovered: boolean
  /** Native sessions: where the output stays on the device. */
  outputOnDevice?: unknown
  createdAt: string
  finishedAt: string | null
  /** On lists. */
  repository?: string
  backend?: 'native' | 'sandbox'
  runner?: { id: string; status: 'online' | 'offline' }
  /** On a single read: the last 4000 characters of output. */
  logTail?: string
}

export interface ExecutionLogs {
  executionId: string
  status: ExecutionStatus
  exitCode: number | null
  entries: { seq: number; stream: 'stdout' | 'stderr'; text: string }[]
  nextAfter: number | null
  truncated: boolean
}

export interface WorkspaceChanges {
  workspaceId: string
  base: { commit: string | null; branch: string | null }
  counts: { added: number; modified: number; deleted: number }
  changes: { path: string; status: string }[]
  truncated: boolean
}

export interface ExecutionOutput {
  executionId: string
  stream: 'stdout' | 'stderr'
  offset: number
  length: number
  size: number
  eof: boolean
  complete: boolean
  dropped: number
  encoding: 'text' | 'base64'
  text?: string
  status: ExecutionStatus
}

export type BrowserOp = 'navigate' | 'screenshot' | 'inspect' | 'interact' | 'console' | 'network' | 'close'

export interface BrowserState {
  url: string | null
  title: string | null
  engine: string | null
  viewport: { name: string; width: number; height: number; mobile: boolean } | null
  status?: number | null
  screenshot?: { image?: { mimeType: string; data: string }; format?: string; imageBytes?: number; width?: number; height?: number; note?: string; path?: string }
  entries?: BrowserConsoleEntry[] | BrowserNetworkEntry[]
  more?: boolean
  nextAfter?: number
  mode?: string
  text?: string
  truncated?: boolean
  [key: string]: unknown
}

export interface BrowserConsoleEntry { seq: number; at: string; level: string; text: string; source?: string }
export interface BrowserNetworkEntry { seq: number; at: string; method: string; url: string; type: string; status: number | null; mimeType?: string; ms?: number; failure?: string; pending?: boolean }

export interface WorkspaceTree { path: string; entries: { path: string; type: string; size?: number; ignored?: boolean }[]; truncated: boolean }
export interface WorkspaceFile { path: string; size: number; hash: string; binary: boolean; content: string | null; message?: string }

export interface WorkspaceQuery { status?: string; runnerId?: string; before?: string; limit?: number }
export interface ExecutionQuery { status?: string; workspaceId?: string; before?: string; limit?: number }

// ---- downloads (S3.2) ----
export interface DownloadArtifact {
  name: string
  component: string
  os: string
  arch: string
  target?: string
  agent?: boolean
  size: number
  sha256: string
  url?: string
}

export interface DownloadManifest {
  version: string
  channel: string
  commit?: string
  publishedAt?: string
  notes?: string
  compatibility: { minimumServer?: string; runnerProtocol?: number; minimumCli?: string }
  artifacts: DownloadArtifact[]
}

export interface ServerVersion {
  product: string
  version: string
  commit?: string
  runnerProtocol: number
  minimumClient: string
  downloads: boolean
}

export interface DownloadsOverview {
  product: string
  server: ServerVersion
  latest: { stable: string | null; beta: string | null }
  releases: DownloadManifest[]
}

export interface Stats {
  period: { from: string; to: string }
  generatedAt: string
  commits: { total: number; human: number; ai: number; branches: { branch: string; commits: number }[] }
  pulls: { opened: number; merged: number; closed: number; openNow: number }
  findings: {
    new: number
    bySeverity: Record<string, number>
    byCategory: Record<string, number>
    closed: { fixed: number; dismissed: number; false_positive: number }
    openNow: number
    blockingNow: number
  }
  docs: { updated: number; flaggedOutdated: number; outdatedNow: number }
  tasks: { started: number; finished: { done: number; failed: number; cancelled: number } }
  blocked: { total: number; byReason: { reason: string; count: number }[] }
}

export interface ReportCreate {
  from: string
  to: string
  title?: string
  commentary: string
}

export interface DocVersionInfo {
  version: number
  title: string
  message: string | null
  author: DocActor | null
  createdAt: string
}

export interface DocEvent {
  id?: number
  kind: 'outdated' | 'current' | 'archived' | 'paths'
  reason: string
  actor?: DocActor | null
  user?: DocActor | null
  createdBy?: DocActor | null
  createdAt: string
}

export interface ContextSection {
  kind: ContextKind
  title: string
  pageId: number | null
  content: string | null
  version: number | null
  outdated: boolean
  updatedAt: string | null
}

export interface DocCreate {
  section?: DocSection
  contextKind?: ContextKind
  parentId?: number | null
  title: string
  slug?: string
  content: string
  message?: string
  position?: number
}

export interface DocUpdate {
  title?: string
  content: string
  baseVersion: number
  message?: string
  parentId?: number | null
  position?: number
}

// ---------------------------------------------------------------- search

export type SearchType =
  | 'all' | 'code' | 'path' | 'symbol' | 'docs' | 'commits' | 'findings' | 'pulls' | 'tasks' | 'releases'

export interface SearchParams {
  q: string
  type?: SearchType
  ref?: string
  mode?: 'text' | 'regex'
  case?: boolean
  exact?: boolean
  path?: string
  branch?: string
  limit?: number
  offset?: number
}

export interface SearchMatch {
  line: number
  text: string
  before?: string[]
  after?: string[]
}

export interface SearchPage<T> {
  total: number
  offset?: number
  limit?: number
  hasMore?: boolean
  truncated?: boolean
  items: T[]
}

export interface SearchResult {
  query: string
  type: SearchType
  ref?: string
  commit?: string
  index: {
    pending: number
    skipped?: { binary?: number; tooLarge?: number; error?: number }
    skippedPaths?: { path: string; reason: 'binary' | 'too_large' | 'error' }[]
    maxFileBytes?: number
  }
  code?: SearchPage<{ path: string; commit?: string; matchCount: number; matches: SearchMatch[] }>
  path?: SearchPage<{ path: string; commit?: string }>
  symbol?: SearchPage<{ name: string; kind: string; path: string; line: number; commit?: string }>
  docs?: SearchPage<{ id: number; section: DocSection; slug: string; title: string; snippet: string; outdated: boolean }>
  commits?: SearchPage<{ id: string; branch: string; message: string; createdAt: string }>
  findings?: SearchPage<{
    id: number
    title: string
    severity: FindingSeverity
    status: FindingStatus
    path: string | null
    lineStart: number | null
    commitId?: string | null
  }>
  pulls?: SearchPage<{
    id: number
    title: string
    status: string
    sourceBranch: string
    targetBranch: string
    createdAt: string
  }>
  tasks?: SearchPage<{
    taskRef: string
    branch: string | null
    tokens: number
    finished: boolean
    finishStatus: string | null
    lastActivityAt: string | null
  }>
  releases?: SearchPage<{
    version: string
    versionType: string
    message: string
    commitId: string
    createdAt: string
  }>
}

export interface FileOutline {
  path: string
  ref: string
  commit: string
  indexed: boolean
  status?: 'text' | 'binary' | 'too_large' | 'error' | 'pending'
  symbols: { name: string; kind: string; line: number }[]
}

// ---------------------------------------------------------------- dependency graph

export type GraphConfidence = 'exact' | 'resolved' | 'candidate'

export interface GraphCoverage {
  files: number
  analyzed: number
  pending: number
  skipped?: number
  unsupported: number
  truncated: number
  languages: string[]
  graph: 'ready' | 'partial'
}

/** Returned instead of data while the graph of a commit is not built yet. */
export interface GraphBuilding {
  status: 'building' | 'pending_index'
  commit: string
  ref?: string
}

export interface GraphStatus {
  commit: string
  ref?: string
  status: 'ready' | 'partial' | 'building' | 'pending_index'
  coverage: GraphCoverage | null
}

interface GraphEnvelope {
  commit: string
  ref: string
  status: 'ready' | 'partial'
  coverage: GraphCoverage
  truncated: Record<string, { total: number; shown: number }>
}

export interface GraphSymbol {
  path: string
  name: string
  kind: string
  line: number
  endLine: number
  exported?: boolean
}

export interface GraphImport {
  spec: string
  line: number
  status: 'exact' | 'namespace' | 'external' | 'unresolved'
  paths?: string[]
  namespace?: string
}

export interface GraphEdge {
  path: string
  symbol?: string
  fromSymbol?: string
  toSymbol?: string
  line: number
  kind: string
  confidence: GraphConfidence
}

export type GraphFile = GraphEnvelope & {
  path: string
  lang: string | null
  analyzed: boolean
  reason?: string
  factsTruncated?: boolean
  symbols: GraphSymbol[]
  imports: GraphImport[]
  uses: GraphEdge[]
  usedBy: GraphEdge[]
  ambiguous: { name: string; line: number; definitions: number }[]
  dynamic: { line: number; reason: string }[]
}

export type GraphSymbolRefs = GraphEnvelope & {
  definition: GraphSymbol
  references: GraphEdge[]
  ambiguous: { count: number }
}

export interface GraphDir {
  path: string
  files: number
  unanalyzed: number
  languages: Record<string, number>
  symbols: number
  exported: string[]
  entryPoints: string[]
}

export type GraphMap = GraphEnvelope & {
  dirs: GraphDir[]
  dirDeps: { from: string; to: string; edges: number }[]
}

export interface GraphImpactHit {
  path: string
  symbol?: string
  distance: number
  confidence: GraphConfidence
  via: string[]
}

export type GraphImpact = GraphEnvelope & {
  changed: { path: string; status: 'added' | 'modified' | 'deleted'; symbols: GraphSymbol[]; removedSymbols: string[] }[]
  impacted: GraphImpactHit[]
  candidates?: GraphImpactHit[]
  dynamic: { path: string; line: number; reason: string }[]
  notAnalyzed: string[]
  depth: number
}

function qs(params: Record<string, string | number | boolean | undefined | null>): string {
  const p = new URLSearchParams()
  for (const [k, v] of Object.entries(params)) {
    if (v !== undefined && v !== null && v !== '') p.set(k, String(v))
  }
  const s = p.toString()
  return s ? `?${s}` : ''
}

// ---------------------------------------------------------------- automations (Phase K)

export type AutomationKind =
  | 'repo_analysis' | 'pr_review' | 'weekly_report' | 'docs_freshness'
  | 'security_review' | 'performance_review' | 'custom'
export type AutomationTrigger = 'schedule' | 'event'
export type AutomationEvent = 'pull.opened' | 'pull.updated' | 'push'
export type AutomationRunStatus = 'pending' | 'running' | 'completed' | 'failed' | 'cancelled'
export type AutomationRunTrigger = 'schedule' | 'event' | 'manual'

export interface Automation {
  id: number
  name: string
  kind: AutomationKind
  triggerType: AutomationTrigger
  schedule: string | null
  timezone: string
  events: AutomationEvent[]
  branchFilter: string | null
  pathFilter: string | null
  instructions: string
  enabled: boolean
  nextRunAt: string | null
  lastRunAt: string | null
  lastRunStatus?: AutomationRunStatus | null
  skippedRuns?: number
  createdAt: string
  updatedAt: string
}

export interface AutomationTemplate {
  kind: AutomationKind
  name: string
  triggerType: AutomationTrigger
  schedule: string | null
  timezone?: string
  events?: AutomationEvent[]
  instructions: string
}

export interface AutomationInput {
  name: string
  kind: AutomationKind
  triggerType: AutomationTrigger
  schedule: string | null
  timezone: string
  events: AutomationEvent[]
  branchFilter: string | null
  pathFilter: string | null
  instructions: string
  enabled: boolean
}

export interface AutomationRun {
  id: number
  automationId: number
  automationName?: string
  automationKind?: AutomationKind
  repositoryId?: number
  status: AutomationRunStatus
  trigger: AutomationRunTrigger
  context: { pull?: { id: number; title?: string } } & Record<string, unknown>
  attempts: number
  claimedActor: { userId?: number; kind?: string; agent?: string | null } | null
  claimedAt: string | null
  finishedAt: string | null
  summary: string | null
  outputs: { findings?: number[]; docs?: number[]; reports?: number[] } | null
  error: string | null
  createdAt: string
}

export interface AutomationRunsQuery {
  status?: AutomationRunStatus
  automationId?: number
  limit?: number
  offset?: number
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
  deleteBranch: (key: string, branch: string) => del(`${repoBase(key)}/branches/${encodePath(branch)}`),
  getStats: (key: string, from?: string, to?: string) =>
    json<Stats>(`${repoBase(key)}/stats${qs({ from, to })}`),
  writeReport: (key: string, body: ReportCreate) => post<DocPage>(`${repoBase(key)}/reports`, body),
  search: (key: string, p: SearchParams) =>
    json<SearchResult>(
      `${repoBase(key)}/search${qs({
        q: p.q,
        type: p.type,
        ref: p.ref,
        mode: p.mode === 'regex' ? 'regex' : undefined,
        case: p.case ? true : undefined,
        exact: p.exact ? true : undefined,
        branch: p.branch,
        path: p.path,
        limit: p.limit,
        offset: p.offset,
      })}`,
    ),
  graphStatus: (key: string, ref: string) =>
    json<GraphStatus>(`${repoBase(key)}/graph/status${qs({ ref })}`),
  graphMap: (key: string, ref: string, path: string, depth: number) =>
    json<GraphMap | GraphBuilding>(`${repoBase(key)}/graph/map${qs({ ref, path, depth })}`),
  graphFile: (key: string, ref: string, path: string, candidates: boolean) =>
    json<GraphFile | GraphBuilding>(
      `${repoBase(key)}/graph/file${qs({ ref, path, include: candidates ? 'candidates' : undefined })}`,
    ),
  graphSymbol: (key: string, ref: string, path: string, name: string, candidates: boolean) =>
    json<GraphSymbolRefs | GraphBuilding>(
      `${repoBase(key)}/graph/symbol${qs({ ref, path, name, include: candidates ? 'candidates' : undefined })}`,
    ),
  graphImpact: (key: string, base: string, head: string, candidates: boolean) =>
    json<GraphImpact | GraphBuilding>(
      `${repoBase(key)}/graph/impact${qs({ base, head, include: candidates ? 'candidates' : undefined })}`,
    ),
  outline: (key: string, path: string, ref: string) =>
    json<FileOutline>(`${repoBase(key)}/outline${qs({ path, ref })}`),
  releases: (key: string) => json<Release[]>(`${repoBase(key)}/releases`),

  pulls: (key: string, status?: PullStatus) =>
    json<PullRequestList>(`${repoBase(key)}/pull-requests${qs({ status })}`),
  pull: (key: string, id: number) => json<PullRequest>(`${repoBase(key)}/pull-requests/${id}`),
  createPull: (key: string, body: PullCreate) => post<PullRequest>(`${repoBase(key)}/pull-requests`, body),
  updatePull: (key: string, id: number, body: PullUpdate) =>
    put<PullRequest>(`${repoBase(key)}/pull-requests/${id}`, body),
  closePull: (key: string, id: number) => post<PullRequest>(`${repoBase(key)}/pull-requests/${id}/close`, {}),
  reopenPull: (key: string, id: number) => post<PullRequest>(`${repoBase(key)}/pull-requests/${id}/reopen`, {}),
  mergePull: (key: string, id: number, body: PullMerge) =>
    post<PullRequest>(`${repoBase(key)}/pull-requests/${id}/merge`, body),
  pullAnalysis: (key: string, id: number) =>
    json<MergeAnalysis>(`${repoBase(key)}/pull-requests/${id}/analysis`),
  pullChecks: (key: string, id: number) =>
    json<PullChecks>(`${repoBase(key)}/pull-requests/${id}/checks`),
  async approvePull(key: string, id: number): Promise<void> {
    await send(`${repoBase(key)}/pull-requests/${id}/approval`, { method: 'POST' })
  },
  withdrawPullApproval: (key: string, id: number) =>
    del(`${repoBase(key)}/pull-requests/${id}/approval`),

  updateRepository: (key: string, body: RepoUpdate) => put<RepositoryInfo>(`${repoBase(key)}`, body),
  deleteRepository: (key: string) => del(`${repoBase(key)}`),
  settings: (key: string) => json<RepoSettings>(`${repoBase(key)}/settings`),
  updateSettings: (key: string, body: Partial<RepoSettings> & { deleteReleases?: boolean }) =>
    put<RepoSettings>(`${repoBase(key)}/settings`, body),
  taskIntegrations: () => json<TaskIntegration[]>('/api/task-integrations'),
  rules: (key: string) => json<{ rules: RepositoryRule[] }>(`${repoBase(key)}/rules`),
  updateRule: (key: string, kind: RuleKind, body: { enabled: boolean; config: RuleConfig }) =>
    put<RepositoryRule>(`${repoBase(key)}/rules/${kind}`, body),

  members: (key: string) => json<Member[]>(`${repoBase(key)}/permissions`),
  setMember: (key: string, userEmail: string, permissions: Permissions) =>
    put<Member>(`${repoBase(key)}/permissions`, { userEmail, ...permissions }),
  removeMember: (key: string, userEmail: string) =>
    del(`${repoBase(key)}/permissions${qs({ userEmail })}`),

  automations: async (key: string) =>
    listOf(await json<Automation[] | { automations: Automation[] }>(`${repoBase(key)}/automations`), 'automations'),
  automationTemplates: async (key: string) =>
    listOf(await json<AutomationTemplate[] | { templates: AutomationTemplate[] }>(`${repoBase(key)}/automations/templates`), 'templates'),
  createAutomation: (key: string, body: AutomationInput) => post<Automation>(`${repoBase(key)}/automations`, body),
  updateAutomation: (key: string, id: number, body: Partial<AutomationInput>) =>
    patch<Automation>(`${repoBase(key)}/automations/${id}`, body),
  runAutomation: (key: string, id: number) => post<AutomationRun>(`${repoBase(key)}/automations/${id}/run`, {}),
  automationRuns: async (key: string, q: AutomationRunsQuery = {}) =>
    listOf(await json<AutomationRun[] | { runs: AutomationRun[] }>(`${repoBase(key)}/automation-runs${qs({ ...q })}`), 'runs'),
  cancelAutomationRun: (key: string, id: number) => post<AutomationRun>(`${repoBase(key)}/automation-runs/${id}/cancel`, {}),

  webhooks: (key: string) => json<{ webhooks: Webhook[] }>(`${repoBase(key)}/webhooks`),
  createWebhook: (key: string, body: WebhookInput) => post<Webhook>(`${repoBase(key)}/webhooks`, body),
  updateWebhook: (key: string, id: number, body: WebhookInput) =>
    put<Webhook>(`${repoBase(key)}/webhooks/${id}`, body),
  deleteWebhook: (key: string, id: number) => del(`${repoBase(key)}/webhooks/${id}`),
  testWebhook: (key: string, id: number) =>
    post<WebhookDelivery>(`${repoBase(key)}/webhooks/${id}/test`, {}),
  webhookDeliveries: (key: string, id: number, limit = 20) =>
    json<{ deliveries: WebhookDelivery[] }>(`${repoBase(key)}/webhooks/${id}/deliveries${qs({ limit })}`),
  redeliver: (key: string, id: number, delivery: number) =>
    post<WebhookDelivery>(`${repoBase(key)}/webhooks/${id}/deliveries/${delivery}/redeliver`, {}),

  pathRules: (key: string) => json<{ rules: PathRule[] }>(`${repoBase(key)}/path-rules`),
  createPathRule: (key: string, body: PathRuleInput) => post<PathRule>(`${repoBase(key)}/path-rules`, body),
  deletePathRule: (key: string, id: number) => del(`${repoBase(key)}/path-rules/${id}`),
  personalTokens: () => json<PersonalToken[]>('/api/auth/tokens'),
  createPersonalToken: (body: PersonalTokenInput) => post<CreatedPersonalToken>('/api/auth/tokens', body),
  revokePersonalToken: (id: number) => del(`/api/auth/tokens/${id}`),
  taskTokens: (key: string) => json<{ tokens: TaskToken[] }>(`${repoBase(key)}/task-tokens`),
  createTaskToken: (key: string, body: TaskTokenInput) =>
    post<CreatedTaskToken>(`${repoBase(key)}/task-tokens`, body),
  revokeTaskToken: (key: string, id: number) => del(`${repoBase(key)}/task-tokens/${id}`),
  finishTaskToken: (key: string, id: number, body: FinishTaskTokenInput) =>
    post<FinishedTaskToken>(`${repoBase(key)}/task-tokens/${id}/finish`, body),
  tasks: (key: string, q: { before?: TaskCursor; limit?: number } = {}) =>
    json<TaskList>(`${repoBase(key)}/tasks${qs(q)}`),
  task: (key: string, taskRef: string) =>
    json<TaskDetail>(`${repoBase(key)}/tasks/${encodeURIComponent(taskRef)}`),
  audit: (key: string, q: AuditQuery) => json<AuditPage>(`${repoBase(key)}/audit${qs({ ...q })}`),
  auditSummary: (key: string, days = 7) =>
    json<AuditSummary>(`${repoBase(key)}/audit/summary${qs({ days })}`),
  findings: (key: string, { status, severity, ...q }: FindingsQuery = {}) =>
    json<FindingsResult>(`${repoBase(key)}/findings${qs({ ...q, status: status?.join(','), severity: severity?.join(',') })}`),
  finding: (key: string, id: number) =>
    json<FindingDetail>(`${repoBase(key)}/findings/${id}`),
  async confirmFinding(key: string, id: number): Promise<void> {
    await send(`${repoBase(key)}/findings/${id}/confirm`, { method: 'POST' })
  },
  async updateFindingStatus(key: string, id: number, body: { status: FindingStatus; reason: string }): Promise<void> {
    await send(`${repoBase(key)}/findings/${id}/status`, {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    })
  },
  docs: (key: string, section?: DocSection) =>
    json<{ pages: DocPageSummary[] }>(`${repoBase(key)}/docs${qs({ section })}`),
  doc: (key: string, id: number, version?: number) =>
    json<DocPage>(`${repoBase(key)}/docs/${id}${qs({ version })}`),
  docVersions: (key: string, id: number) =>
    json<{ versions: DocVersionInfo[] }>(`${repoBase(key)}/docs/${id}/versions`),
  docEvents: (key: string, id: number) =>
    json<{ events: DocEvent[] }>(`${repoBase(key)}/docs/${id}/events`),
  createDoc: (key: string, body: DocCreate) => post<DocPage>(`${repoBase(key)}/docs`, body),
  updateDoc: (key: string, id: number, body: DocUpdate) => put<DocPage>(`${repoBase(key)}/docs/${id}`, body),
  setDocPaths: (key: string, id: number, paths: string[]) =>
    put<DocPage>(`${repoBase(key)}/docs/${id}/paths`, { paths }),
  setDocOutdated: (key: string, id: number, body: { outdated: boolean; reason: string }) =>
    post<DocPage>(`${repoBase(key)}/docs/${id}/outdated`, body),
  archiveDoc: (key: string, id: number, reason: string) =>
    post<DocPage>(`${repoBase(key)}/docs/${id}/archive`, { reason }),
  projectContext: (key: string) => json<{ sections: ContextSection[] }>(`${repoBase(key)}/context`),
  runners: () => json<{ runners: Runner[] }>('/api/runners'),
  repoRunners: (key: string) => json<{ runners: Runner[] }>(`${repoBase(key)}/runners`),
  checkpoints: (key: string, q: { taskRef?: string; before?: number; limit?: number } = {}) =>
    json<CheckpointList>(`${repoBase(key)}/checkpoints${qs(q)}`),
  checkpoint: (key: string, taskRef: string, version?: number) =>
    json<CheckpointDetail>(`${repoBase(key)}/checkpoints/${encodeURIComponent(taskRef)}${qs({ version })}`),
  runnerAction: (id: string, action: 'pause' | 'resume') => post<unknown>(`/api/runners/${encodeURIComponent(id)}/${action}`, {}),
  setRunnerRepositories: (id: string, repositories: string[]) =>
    put<{ id: string; repositories: string[] }>(`/api/runners/${encodeURIComponent(id)}/repositories`, { repositories }),
  executionOutput: (key: string, id: string, q: { stream?: 'stdout' | 'stderr'; offset?: number; length?: number } = {}) =>
    json<ExecutionOutput>(`${repoBase(key)}/executions/${encodeURIComponent(id)}/output${qs({ ...q })}`),
  sendExecutionInput: (key: string, id: string, body: { data?: string; signal?: 'interrupt' | 'eof' | 'terminate' | 'kill' }) =>
    post<unknown>(`${repoBase(key)}/executions/${encodeURIComponent(id)}/input`, body),
  browser: (key: string, workspaceId: string, op: BrowserOp, body: Record<string, unknown> = {}) =>
    post<BrowserState>(`${repoBase(key)}/workspaces/${encodeURIComponent(workspaceId)}/browser/${op}`, body),
  workspaceTree: (key: string, id: string, path = '') =>
    json<WorkspaceTree>(`${repoBase(key)}/workspaces/${encodeURIComponent(id)}/tree${qs({ path: path || undefined, depth: 1, limit: 1000 })}`),
  workspaceFile: (key: string, id: string, path: string) =>
    json<WorkspaceFile>(`${repoBase(key)}/workspaces/${encodeURIComponent(id)}/files${qs({ path })}`),
  destroyWorkspace: (key: string, id: string) => post<unknown>(`${repoBase(key)}/workspaces/${encodeURIComponent(id)}/destroy`, {}),
  createEnrollment: (body: { name: string; repositories: string[] }) =>
    post<{ enrollToken: string; name: string; expiresAt: string }>('/api/runners/enrollments', body),
  revokeRunner: (id: string) => del(`/api/runners/${encodeURIComponent(id)}`),
  workspaces: (q: WorkspaceQuery = {}) => json<{ workspaces: Workspace[]; nextBefore: string | null }>(`/api/workspaces${qs({ ...q })}`),
  executions: (q: ExecutionQuery = {}) => json<{ executions: Execution[]; nextBefore: string | null }>(`/api/executions${qs({ ...q })}`),
  repoWorkspaces: (key: string, q: WorkspaceQuery = {}) =>
    json<{ workspaces: Workspace[]; nextBefore: string | null }>(`${repoBase(key)}/workspaces${qs({ ...q })}`),
  repoExecutions: (key: string, q: ExecutionQuery = {}) =>
    json<{ executions: Execution[]; nextBefore: string | null }>(`${repoBase(key)}/executions${qs({ ...q })}`),
  workspace: (key: string, id: string) => json<Workspace>(`${repoBase(key)}/workspaces/${encodeURIComponent(id)}`),
  workspaceChanges: (key: string, id: string) => json<WorkspaceChanges>(`${repoBase(key)}/workspaces/${encodeURIComponent(id)}/changes`),
  execution: (key: string, id: string) => json<Execution>(`${repoBase(key)}/executions/${encodeURIComponent(id)}`),
  executionLogs: (key: string, id: string, q: { after?: number; limit?: number; stream?: 'stdout' | 'stderr' } = {}) =>
    json<ExecutionLogs>(`${repoBase(key)}/executions/${encodeURIComponent(id)}/logs${qs({ ...q })}`),
  cancelExecution: (key: string, id: string) => post<Execution>(`${repoBase(key)}/executions/${encodeURIComponent(id)}/cancel`, {}),
  version: () => json<ServerVersion>('/api/version'),
  downloads: () => json<DownloadsOverview>('/api/downloads'),
  findingStats: (key: string, days = 90) =>
    json<FindingStats>(`${repoBase(key)}/findings/stats${qs({ days })}`),
  repoTokens: (key: string) => json<{ tokens: RepoToken[] }>(`${repoBase(key)}/tokens`),
  effectivePathRules: (key: string) => json<EffectivePathRules>(`${repoBase(key)}/path-rules/effective`),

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
