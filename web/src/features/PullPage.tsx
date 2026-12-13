'use client'

import { lazy, Suspense, useState } from 'react'
import type { FormEvent } from 'react'
import Link from 'next/link'
import { useParams, useRouter, useSearchParams } from 'next/navigation'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Check, CircleCheck, CircleX, GitMerge, Loader2, Pencil, ShieldCheck } from 'lucide-react'
import { ApiError, api } from '../lib/api'
import type { Finding, MergeConflict, MergeStrategy, PullChecks, PullRequest } from '../lib/api'
import { fullDate, shortId, timeAgo } from '../lib/format'
import { useSelf } from '../lib/queries'
import { commitUrl, compareUrl, findingsUrl, pullsUrl } from '../lib/refs'
import dynamic from 'next/dynamic'
import { FindingSeverityBadge, FindingStatusBadge } from '../components/findingParts'
import { ImpactPanel } from '../components/graphParts'
import { BranchFlow, PullStatusBadge } from '../components/pullParts'
import { useRepoCtx } from '../components/RepoLayout'
import { runName, RunOutputs } from '../components/automationRuns'
import { RunStatusBadge } from '../components/automationParts'
import { RuleDetailList, ruleLabels } from '../components/ruleParts'
import { Badge, Box, btn, btnPrimary, CommitLink, Empty, ErrorBox, input, PageHeader, Spinner } from '../components/ui'

const DiffView = dynamic(() => import('../components/DiffView').then((module) => module.DiffView), {
  loading: () => <Spinner label="Loading diff viewer" />,
})

const Markdown = lazy(() => import('../components/Markdown'))

const strategies: { value: MergeStrategy; label: string }[] = [
  { value: 'no-ff', label: 'Merge commit' },
  { value: 'squash', label: 'Squash' },
  { value: 'fast-forward', label: 'Fast-forward only' },
  { value: 'rebase', label: 'Rebase' },
]

const tabs = ['files', 'overview', 'merge', 'findings'] as const
type Tab = (typeof tabs)[number]

const approvalErrors: Record<string, string> = {
  self_approval: 'You cannot approve your own pull request.',
  human_approval_required: 'Only human users can approve pull requests.',
}

function FilesChanged({ repo, pr }: { repo: string; pr: PullRequest }) {
  const diff = useQuery({
    queryKey: ['compare', repo, pr.targetBranch, pr.sourceBranch],
    queryFn: () => api.compare(repo, pr.targetBranch, pr.sourceBranch),
    retry: false,
  })
  if (diff.isPending) return <Spinner />
  if (diff.isError) return <ErrorBox error={diff.error} />
  return (
    <div className="space-y-3">
      <div className="text-sm text-muted">
        Comparing <Link href={compareUrl(repo, pr.targetBranch, pr.sourceBranch)}>{pr.targetBranch}...{pr.sourceBranch}</Link>
        {diff.data.identical && ' - the branches are identical.'}
      </div>
      <DiffView diff={diff.data} />
    </div>
  )
}

function ConflictList({ conflicts }: { conflicts: MergeConflict[] }) {
  return (
    <ul className="divide-y divide-line">
      {conflicts.map((c) => (
        <li key={c.filePath} className="px-3 py-2 text-sm">
          <code className="break-all">{c.filePath}</code>
          {c.conflictType && <span className="ml-2 text-xs text-muted">{c.conflictType.replace('_', ' / ').toLowerCase()}</span>}
          {c.description && <div className="text-xs text-muted">{c.description}</div>}
        </li>
      ))}
    </ul>
  )
}

function Analysis({ repo, pr }: { repo: string; pr: PullRequest }) {
  const a = useQuery({
    queryKey: ['pull', repo, pr.id, 'analysis', pr.sourceHeadCommitId, pr.targetHeadCommitId],
    queryFn: () => api.pullAnalysis(repo, pr.id),
    retry: false,
  })
  if (a.isPending) return <Spinner />
  if (a.isError) return <ErrorBox error={a.error} />
  const d = a.data
  return (
    <div className="space-y-3">
      <Box title="Merge analysis">
        <div className="space-y-2 p-3 text-sm">
          <div className="flex flex-wrap items-center gap-2">
            {d.canAutoMerge ? <Badge tone="good">Can be merged automatically</Badge> : <Badge tone="bad">Conflicts must be resolved</Badge>}
            {d.canFastForward && <Badge>Fast-forward possible</Badge>}
          </div>
          {d.summary && <p>{d.summary}</p>}
          <dl className="grid grid-cols-2 gap-x-4 gap-y-1 sm:grid-cols-4">
            <div><dt className="text-xs text-muted">Commits ahead</dt><dd>{d.commitsAhead}</dd></div>
            <div><dt className="text-xs text-muted">Commits behind</dt><dd>{d.commitsBehind}</dd></div>
            <div><dt className="text-xs text-muted">Files changed in source</dt><dd>{d.filesChangedInSource}</dd></div>
            <div><dt className="text-xs text-muted">Files changed in target</dt><dd>{d.filesChangedInTarget}</dd></div>
          </dl>
          {d.mergeBase && <div className="text-xs text-muted">Merge base <Link href={commitUrl(repo, d.mergeBase)} className="font-mono">{shortId(d.mergeBase)}</Link></div>}
        </div>
      </Box>
      {d.conflicts.length > 0 && (
        <Box title={`Conflicts (${d.conflicts.length})`}>
          <ConflictList conflicts={d.conflicts} />
        </Box>
      )}
    </div>
  )
}

function PullImpact({ repo, pr }: { repo: string; pr: PullRequest }) {
  // Compare against the merge base so changes that only landed on the target are not counted.
  const a = useQuery({
    queryKey: ['pull', repo, pr.id, 'analysis', pr.sourceHeadCommitId, pr.targetHeadCommitId],
    queryFn: () => api.pullAnalysis(repo, pr.id),
    retry: false,
  })
  if (a.isPending) return null
  const head = pr.sourceHeadCommitId ?? pr.sourceBranch
  const base = a.data?.mergeBase ?? pr.targetHeadCommitId ?? pr.targetBranch
  return <ImpactPanel repo={repo} base={base} head={head} refName={head} />
}

function FindingsPanel({ repo, pr }: { repo: string; pr: PullRequest }) {
  const byPull = useQuery({
    queryKey: ['findings', repo, 'pull', pr.id],
    queryFn: () => api.findings(repo, { pullId: pr.id, limit: 200 }),
  })
  const byBranch = useQuery({
    queryKey: ['findings', repo, 'branch', pr.sourceBranch],
    queryFn: () => api.findings(repo, { branch: pr.sourceBranch, status: ['open', 'confirmed', 'needs_recheck'], limit: 200 }),
  })
  if (byPull.isPending || byBranch.isPending) return <Spinner />
  if (byPull.isError) return <ErrorBox error={byPull.error} />
  if (byBranch.isError) return <ErrorBox error={byBranch.error} />

  const merged = new Map<number, Finding>()
  for (const f of [...byPull.data.findings, ...byBranch.data.findings]) merged.set(f.id, f)
  const findings = [...merged.values()].sort((a, b) => b.id - a.id)
  const blocking = findings.filter((f) => f.blocking).length
  const truncated = byPull.data.nextBefore !== null || byBranch.data.nextBefore !== null

  return (
    <div className="space-y-3">
      {blocking > 0 && (
        <div className="flex items-start gap-2 rounded-md border border-warn p-3 text-sm" role="alert">
          <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-warn" aria-hidden />
          <span>Findings marked as blocking ({blocking}). See Checks for the merge status.</span>
        </div>
      )}
      <Box title={`Findings (${findings.length}${truncated ? '+' : ''})`}>
        {findings.length === 0 ? (
          <Empty>No findings for this pull request or its source branch.</Empty>
        ) : (
          <ul>
            {findings.map((f) => (
              <li key={f.id} className="flex flex-wrap items-center gap-2 border-b border-line px-3 py-2 text-sm last:border-b-0">
                <FindingSeverityBadge severity={f.severity} />
                <FindingStatusBadge status={f.status} />
                {f.blocking && <Badge tone="bad">Blocking</Badge>}
                <Link href={findingsUrl(repo, f.id)} className="min-w-0 wrap-anywhere font-medium">{f.title}</Link>
                <code className="break-all text-xs text-muted">{f.path}{f.lineStart !== null ? `:${f.lineStart}` : ''}</code>
              </li>
            ))}
          </ul>
        )}
      </Box>
    </div>
  )
}

function ReviewRuns({ repo, pr }: { repo: string; pr: PullRequest }) {
  const runs = useQuery({
    queryKey: ['automation-runs', repo, 'pull', pr.id],
    queryFn: async () => (await api.automationRuns(repo, { limit: 100 })).filter((r) => r.context?.pull?.id === pr.id),
    refetchInterval: 20_000,
  })
  const names = useQuery({ queryKey: ['automations', repo], queryFn: () => api.automations(repo) })
  if (runs.isPending || runs.isError || runs.data.length === 0) return null
  const map = new Map((names.data ?? []).map((a) => [a.id, a]))
  const reviews = runs.data.filter((r) => (r.automationKind ?? map.get(r.automationId)?.kind) === 'pr_review')
  if (reviews.length === 0) return null
  return (
    <Box title="Automated reviews">
      <ul>
        {reviews.map((run) => (
          <li key={run.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-line px-3 py-2 text-sm last:border-b-0">
            <span className="font-medium">{runName(run, new Map([...map].map(([id, a]) => [id, a.name])))}</span>
            <RunStatusBadge status={run.status} />
            <time className="text-xs text-muted" dateTime={run.createdAt} title={fullDate(run.createdAt)}>{timeAgo(run.createdAt)}</time>
            {run.status === 'pending' && <span className="text-xs text-muted">Waiting for an agent</span>}
            {run.error && <span className="text-xs text-bad wrap-anywhere">{run.error}</span>}
            <RunOutputs repo={repo} outputs={run.outputs} />
          </li>
        ))}
      </ul>
    </Box>
  )
}

function CheckResults({ repo, results }: { repo: string; results: PullChecks }) {
  const { checks, approvals } = results
  return (
    <>
      {checks.length === 0 ? <p className="px-3 py-2 text-sm text-muted">No repository rules to check.</p> : (
        <ul className="divide-y divide-line">
          {checks.map(({ rule, passed, message, details }) => (
            <li key={rule} className="wrap-anywhere px-3 py-2 text-sm">
              <div className="flex flex-wrap items-center gap-2">
                <Badge tone={passed ? 'good' : 'bad'}>{passed ? 'Passed' : 'Failed'}</Badge>
                <span className="font-medium">{ruleLabels[rule] ?? rule}</span>
              </div>
              <p className="mt-1">{message}</p>
              <RuleDetailList details={details} repo={repo} />
            </li>
          ))}
        </ul>
      )}
      <div className="space-y-1 border-t border-line px-3 py-2 text-sm">
        <p className="font-medium">Approvals ({approvals.valid}/{approvals.required} valid/required)</p>
        {approvals.approvers.length === 0 ? <p className="text-muted">No approvals yet.</p> : (
          <ul className="space-y-1">
            {approvals.approvers.map(({ email, commitId, current }) => (
              <li key={email} className="flex flex-wrap items-center gap-2">
                <span className="min-w-0 wrap-anywhere">{email}</span>
                <CommitLink repo={repo} id={commitId} />
                {!current && <Badge tone="warn">Previous head</Badge>}
              </li>
            ))}
          </ul>
        )}
      </div>
    </>
  )
}

function ReviewControls({ repo, pr, canPush, canMerge, onDone }: {
  repo: string
  pr: PullRequest
  canPush: boolean
  canMerge: boolean
  onDone: () => void
}) {
  const qc = useQueryClient()
  const self = useSelf()
  const open = pr.status === 'OPEN'
  const checksKey = ['pull-checks', repo, pr.id]
  const checks = useQuery({
    queryKey: [...checksKey, pr.sourceHeadCommitId, pr.targetHeadCommitId, pr.status],
    queryFn: () => api.pullChecks(repo, pr.id),
  })
  const refreshChecks = () => qc.invalidateQueries({ queryKey: checksKey })
  const approval = useMutation({
    mutationFn: (action: 'approve' | 'withdraw') => action === 'approve'
      ? api.approvePull(repo, pr.id)
      : api.withdrawPullApproval(repo, pr.id),
    onSettled: refreshChecks,
  })
  const error = approval.error
  const approvalMessage = error instanceof ApiError && error.status === 403 && approvalErrors[error.code]
  const email = self.data?.email.toLowerCase()
  const ownApproval = checks.data?.approvals.approvers.some((approver) => approver.email.toLowerCase() === email)
  const failures = checks.data?.checks.filter((check) => !check.passed) ?? []
  const mergeable = checks.isSuccess && checks.data.mergeable
  const blockedMessage = checks.isError
    ? 'Could not verify the repository checks.'
    : checks.data?.mergeable === false ? 'Repository checks are blocking this merge.' : undefined

  return (
    <>
      <Box title="Checks">
        {checks.data ? <CheckResults repo={repo} results={checks.data} /> : checks.isPending && <Spinner />}
        {checks.isError && <ErrorBox error={checks.error} />}
        {canPush && (open || ownApproval) && (
          <div className="flex flex-wrap gap-2 border-t border-line px-3 py-2">
            {open && <button type="button" className={btn} disabled={approval.isPending} onClick={() => approval.mutate('approve')}>Approve</button>}
            <button
              type="button"
              className={btn}
              disabled={approval.isPending || Boolean(email && checks.data && !ownApproval)}
              onClick={() => approval.mutate('withdraw')}
            >
              Withdraw approval
            </button>
          </div>
        )}
        {approvalMessage ? <p className="px-3 py-2 text-sm text-bad" role="alert">{approvalMessage}</p> : error && <ErrorBox error={error} />}
      </Box>
      {open && canMerge && (
        <MergeBox
          repo={repo}
          pr={pr}
          onDone={onDone}
          refreshChecks={refreshChecks}
          disabled={!mergeable || checks.isFetching || approval.isPending}
          failures={checks.data?.mergeable === false ? failures : []}
          blockedMessage={blockedMessage}
        />
      )}
    </>
  )
}

function MergeBox({ repo, pr, onDone, refreshChecks, disabled, failures, blockedMessage }: {
  repo: string
  pr: PullRequest
  onDone: () => void
  refreshChecks: () => Promise<void>
  disabled: boolean
  failures: PullChecks['checks']
  blockedMessage?: string
}) {
  const [strategy, setStrategy] = useState<MergeStrategy>('no-ff')
  const [message, setMessage] = useState('')
  const [autoResolve, setAutoResolve] = useState(false)
  const merge = useMutation({
    mutationFn: () =>
      api.mergePull(repo, pr.id, {
        strategy,
        message: message.trim() || undefined,
        autoResolve: autoResolve || undefined,
      }),
    onSuccess: onDone,
    onSettled: refreshChecks,
  })
  const err = merge.error
  const conflicts =
    err instanceof ApiError && err.status === 409
      ? ((err.body as { conflicts?: MergeConflict[] } | null)?.conflicts ?? [])
      : null

  return (
    <Box title="Merge pull request">
      <form
        className="space-y-3 p-3"
        onSubmit={(e: FormEvent) => {
          e.preventDefault()
          if (!disabled && !merge.isPending) merge.mutate()
        }}
      >
        <div className="grid gap-3 sm:grid-cols-2">
          <label className="text-sm font-medium">
            Strategy
            <select value={strategy} onChange={(e) => setStrategy(e.target.value as MergeStrategy)} className={`mt-1 ${input}`}>
              {strategies.map((s) => <option key={s.value} value={s.value}>{s.label}</option>)}
            </select>
          </label>
          <label className="text-sm font-medium">
            Message (optional)
            <input value={message} onChange={(e) => setMessage(e.target.value)} maxLength={500} className={`mt-1 ${input}`} />
          </label>
        </div>
        <label className="flex items-center gap-2 text-sm">
          <input type="checkbox" checked={autoResolve} onChange={(e) => setAutoResolve(e.target.checked)} />
          Auto-resolve conflicts (target side wins)
        </label>
        {err && conflicts !== null ? (
          <div className="rounded-md border border-bad" role="alert">
            <div className="flex items-center gap-2 border-b border-line bg-bad-soft px-3 py-2 text-sm font-medium">
              <AlertTriangle className="h-4 w-4 text-bad" aria-hidden /> Merge conflicts - the pull request stays open
            </div>
            {conflicts.length > 0 ? <ConflictList conflicts={conflicts} /> : <div className="p-3 text-sm">{err.message}</div>}
          </div>
        ) : (
          err && <ErrorBox error={err} repo={repo} />
        )}
        {blockedMessage && (
          <div className="wrap-anywhere text-sm text-bad">
            <p className="font-medium">{failures.length > 0 ? 'Merge blocked' : blockedMessage}</p>
            {failures.length > 0 && (
              <ul className="list-disc space-y-1 pl-5">
                {failures.map(({ rule, message }) => <li key={rule}>{message || ruleLabels[rule] || rule}</li>)}
              </ul>
            )}
          </div>
        )}
        <button type="submit" className={btnPrimary} disabled={disabled || merge.isPending}>
          <Check className="h-4 w-4" aria-hidden /> {merge.isPending ? 'Merging…' : 'Merge pull request'}
        </button>
      </form>
    </Box>
  )
}

function EditForm({ repo, pr, onDone, onCancel }: { repo: string; pr: PullRequest; onDone: () => void; onCancel: () => void }) {
  const [title, setTitle] = useState(pr.title)
  const [description, setDescription] = useState(pr.description ?? '')
  const save = useMutation({
    mutationFn: () => api.updatePull(repo, pr.id, { title: title.trim(), description }),
    onSuccess: onDone,
  })
  return (
    <form
      className="space-y-3"
      onSubmit={(e) => {
        e.preventDefault()
        if (title.trim()) save.mutate()
      }}
    >
      <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required aria-label="Title" className={input} />
      <textarea value={description} onChange={(e) => setDescription(e.target.value)} maxLength={4000} rows={6} aria-label="Description" className={input} />
      {save.isError && <ErrorBox error={save.error} />}
      <div className="flex gap-2">
        <button type="submit" className={btnPrimary} disabled={save.isPending}>{save.isPending ? 'Saving…' : 'Save'}</button>
        <button type="button" className={btn} onClick={onCancel}>Cancel</button>
      </div>
    </form>
  )
}

/** One line that answers "can this merge?" without leaving the diff. Reads the same checks as the Overview tab. */
function ReviewBar({ repo, pr, onOpen }: { repo: string; pr: PullRequest; onOpen: () => void }) {
  const checks = useQuery({
    queryKey: ['pull-checks', repo, pr.id, pr.sourceHeadCommitId, pr.targetHeadCommitId, pr.status],
    queryFn: () => api.pullChecks(repo, pr.id),
  })
  if (pr.status !== 'OPEN') return null
  const failing = checks.data?.checks.filter((check) => !check.passed).length ?? 0
  const approvals = checks.data?.approvals
  return (
    <div className="review-bar" role="status" aria-label="Merge readiness">
      {checks.isPending ? <span className="status"><Loader2 size={14} className="animate-spin" aria-hidden /> Checking</span>
        : checks.isError ? <span className="status text-bad"><CircleX size={14} aria-hidden /> Checks could not be verified</span>
        : checks.data.mergeable ? <span className="status text-good"><CircleCheck size={14} aria-hidden /> Ready to merge</span>
        : <span className="status text-bad"><CircleX size={14} aria-hidden /> {failing ? `${failing} ${failing === 1 ? 'check blocks' : 'checks block'} the merge` : 'Not mergeable yet'}</span>}
      {approvals && <span className="status text-muted"><ShieldCheck size={14} aria-hidden /> {approvals.valid} of {approvals.required} required approvals</span>}
      <span className="toolbar-spacer" />
      <button type="button" className="button button--sm" onClick={onOpen}><GitMerge size={13} aria-hidden /> Review and merge</button>
    </div>
  )
}

export default function PullPage() {
  const { key, perms } = useRepoCtx()
  const { id: idParam = '' } = useParams<{ id: string }>()
  const id = Number(idParam)
  const qc = useQueryClient()
  const router = useRouter()
  const params = useSearchParams()
  const requested = params.get('tab')
  const tab: Tab = tabs.includes(requested as Tab) ? requested as Tab : 'files'
  const setTab = (next: Tab) => router.replace(next === 'files' ? '?' : `?tab=${next}`, { scroll: false })
  const [editing, setEditing] = useState(false)
  const pull = useQuery({
    queryKey: ['pull', key, id],
    queryFn: () => api.pull(key, id),
    enabled: Number.isInteger(id),
    retry: false,
  })
  const refresh = () => {
    setEditing(false)
    for (const k of ['pull', 'pulls', 'refs', 'findings', 'compare', 'commits']) void qc.invalidateQueries({ queryKey: [k] })
  }
  const setStatus = useMutation({
    mutationFn: (action: 'close' | 'reopen') => (action === 'close' ? api.closePull(key, id) : api.reopenPull(key, id)),
    onSuccess: () => {
      refresh()
      void qc.invalidateQueries({ queryKey: ['pull-checks', key, id] })
    },
  })

  if (!Number.isInteger(id)) return <ErrorBox error={new Error('Invalid pull request id')} />
  if (pull.isPending) return <Spinner />
  if (pull.isError) return <ErrorBox error={pull.error} />
  const pr = pull.data
  const p = perms?.permissions
  const open = pr.status === 'OPEN'
  const tabLabels: Record<Tab, string> = { files: 'Files changed', overview: 'Overview', merge: 'Merge analysis', findings: 'Findings' }
  const actions = !editing && p?.canPush && (
    <>
      {open && <button type="button" className="button" onClick={() => setEditing(true)}><Pencil size={14} aria-hidden /> Edit</button>}
      {open && <button type="button" className="button" disabled={setStatus.isPending} onClick={() => setStatus.mutate('close')}>Close</button>}
      {pr.status === 'CLOSED' && <button type="button" className="button" disabled={setStatus.isPending} onClick={() => setStatus.mutate('reopen')}>Reopen</button>}
    </>
  )

  return (
    <div className="stack" style={{ gap: 16 }}>
      {editing ? (
        <div className="panel panel-body"><EditForm repo={key} pr={pr} onDone={refresh} onCancel={() => setEditing(false)} /></div>
      ) : (
        <PageHeader
          eyebrow={<><Link className="link-quiet" href={pullsUrl(key)}>Pull requests</Link><span className="text-hint">/</span><span>#{pr.id}</span></>}
          title={<>{pr.title} <span className="font-normal text-muted">#{pr.id}</span></>}
          subtitle={
            <span className="flex flex-wrap items-center gap-x-3 gap-y-1 text-[13px]">
              <PullStatusBadge status={pr.status} />
              <BranchFlow source={pr.sourceBranch} target={pr.targetBranch} />
              <span className="wrap-anywhere">opened by {pr.createdBy}</span>
              <time dateTime={pr.createdAt} title={fullDate(pr.createdAt)}>{timeAgo(pr.createdAt)}</time>
              {pr.mergedAt && (
                <span title={fullDate(pr.mergedAt)}>
                  merged {timeAgo(pr.mergedAt)}{pr.mergedBy ? ` by ${pr.mergedBy}` : ''}
                  {pr.mergeCommitId && <> (<Link href={commitUrl(key, pr.mergeCommitId)} className="font-mono">{shortId(pr.mergeCommitId)}</Link>)</>}
                </span>
              )}
              {pr.status === 'CLOSED' && pr.closedAt && <span title={fullDate(pr.closedAt)}>closed {timeAgo(pr.closedAt)}</span>}
            </span>
          }
          actions={actions}
        />
      )}
      {setStatus.isError && <ErrorBox error={setStatus.error} />}
      <ReviewBar repo={key} pr={pr} onOpen={() => setTab('overview')} />

      <div className="tabs" role="tablist" aria-label="Pull request sections">
        {tabs.map((t) => (
          <button key={t} type="button" role="tab" id={`tab-${t}`} aria-selected={tab === t} aria-controls="pull-tabpanel" onClick={() => setTab(t)}>
            {tabLabels[t]}
          </button>
        ))}
      </div>
      <div id="pull-tabpanel" role="tabpanel" aria-labelledby={`tab-${tab}`}>
        {tab === 'files' && <FilesChanged repo={key} pr={pr} />}
        {tab === 'overview' && (
          <div className="split">
            <div className="stack">
              <Box title="Description">
                <div className="p-3">
                  {pr.description ? <Suspense fallback={<Spinner />}><Markdown text={pr.description} /></Suspense> : <span className="text-sm text-muted">No description provided.</span>}
                </div>
              </Box>
              <ReviewRuns repo={key} pr={pr} />
              <PullImpact repo={key} pr={pr} />
            </div>
            <div className="stack">
              <ReviewControls key={`${key}/${pr.id}`} repo={key} pr={pr} canPush={p?.canPush === true} canMerge={p?.canMerge === true} onDone={refresh} />
              {open && perms && !p?.canMerge && <p className="text-sm text-muted">You do not have permission to merge this pull request.</p>}
            </div>
          </div>
        )}
        {tab === 'merge' && <Analysis repo={key} pr={pr} />}
        {tab === 'findings' && <FindingsPanel repo={key} pr={pr} />}
      </div>
    </div>
  )
}
