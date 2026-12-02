import { lazy, Suspense, useState } from 'react'
import type { FormEvent } from 'react'
import { Link, useParams } from 'react-router-dom'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { AlertTriangle, Check } from 'lucide-react'
import { ApiError, api } from '../lib/api'
import type { Finding, MergeConflict, MergeStrategy, PullRequest } from '../lib/api'
import { fullDate, shortId, timeAgo } from '../lib/format'
import { commitUrl, compareUrl, findingsUrl, pullsUrl } from '../lib/refs'
import { DiffView } from '../components/DiffView'
import { FindingSeverityBadge, FindingStatusBadge } from '../components/findingParts'
import { BranchFlow, PullStatusBadge } from '../components/pullParts'
import { useRepoCtx } from '../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../components/ui'

const Markdown = lazy(() => import('../components/Markdown'))

const strategies: { value: MergeStrategy; label: string }[] = [
  { value: 'no-ff', label: 'Merge commit' },
  { value: 'squash', label: 'Squash' },
  { value: 'fast-forward', label: 'Fast-forward only' },
  { value: 'rebase', label: 'Rebase' },
]

const tabs = ['files', 'merge', 'findings'] as const
type Tab = (typeof tabs)[number]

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
        Comparing <Link to={compareUrl(repo, pr.targetBranch, pr.sourceBranch)}>{pr.targetBranch}...{pr.sourceBranch}</Link>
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
          {d.mergeBase && <div className="text-xs text-muted">Merge base <Link to={commitUrl(repo, d.mergeBase)} className="font-mono">{shortId(d.mergeBase)}</Link></div>}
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
          <span>Blocking findings: {blocking} - merge rules will block these once repository rules are enabled.</span>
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
                <Link to={findingsUrl(repo, f.id)} className="min-w-0 wrap-anywhere font-medium">{f.title}</Link>
                <code className="break-all text-xs text-muted">{f.path}{f.lineStart !== null ? `:${f.lineStart}` : ''}</code>
              </li>
            ))}
          </ul>
        )}
      </Box>
    </div>
  )
}

function MergeBox({ repo, pr, onDone }: { repo: string; pr: PullRequest; onDone: () => void }) {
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
          merge.mutate()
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
          err && <ErrorBox error={err} />
        )}
        <button type="submit" className={btnPrimary} disabled={merge.isPending}>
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

export default function PullPage() {
  const { key, perms } = useRepoCtx()
  const { id: idParam = '' } = useParams()
  const id = Number(idParam)
  const qc = useQueryClient()
  const [tab, setTab] = useState<Tab>('files')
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
    onSuccess: refresh,
  })

  if (!Number.isInteger(id)) return <ErrorBox error={new Error('Invalid pull request id')} />
  if (pull.isPending) return <Spinner />
  if (pull.isError) return <ErrorBox error={pull.error} />
  const pr = pull.data
  const p = perms?.permissions
  const open = pr.status === 'OPEN'
  const tabLabels: Record<Tab, string> = { files: 'Files changed', merge: 'Merge analysis', findings: 'Findings' }

  return (
    <div className="space-y-4">
      <div>
        <div className="mb-1 text-sm"><Link to={pullsUrl(key)}>Pull requests</Link></div>
        {editing ? (
          <EditForm repo={key} pr={pr} onDone={refresh} onCancel={() => setEditing(false)} />
        ) : (
          <>
            <h1 className="wrap-anywhere text-xl font-semibold">
              {pr.title} <span className="font-normal text-muted">#{pr.id}</span>
            </h1>
            <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-sm text-muted">
              <PullStatusBadge status={pr.status} />
              <BranchFlow source={pr.sourceBranch} target={pr.targetBranch} />
              <span className="wrap-anywhere">opened by {pr.createdBy}</span>
              <time dateTime={pr.createdAt} title={fullDate(pr.createdAt)}>{timeAgo(pr.createdAt)}</time>
              {pr.mergedAt && (
                <span title={fullDate(pr.mergedAt)}>
                  merged {timeAgo(pr.mergedAt)}{pr.mergedBy ? ` by ${pr.mergedBy}` : ''}
                  {pr.mergeCommitId && <> (<Link to={commitUrl(key, pr.mergeCommitId)} className="font-mono">{shortId(pr.mergeCommitId)}</Link>)</>}
                </span>
              )}
              {pr.status === 'CLOSED' && pr.closedAt && <span title={fullDate(pr.closedAt)}>closed {timeAgo(pr.closedAt)}</span>}
            </div>
          </>
        )}
      </div>

      {!editing && (
        <Box
          title="Description"
          right={
            <>
              {open && p?.canPush && <button type="button" className={btn} onClick={() => setEditing(true)}>Edit</button>}
              {open && p?.canPush && (
                <button type="button" className={btn} disabled={setStatus.isPending} onClick={() => setStatus.mutate('close')}>Close</button>
              )}
              {pr.status === 'CLOSED' && p?.canPush && (
                <button type="button" className={btn} disabled={setStatus.isPending} onClick={() => setStatus.mutate('reopen')}>Reopen</button>
              )}
            </>
          }
        >
          <div className="p-3">
            {pr.description ? <Suspense fallback={<Spinner />}><Markdown text={pr.description} /></Suspense> : <span className="text-sm text-muted">No description provided.</span>}
          </div>
        </Box>
      )}
      {setStatus.isError && <ErrorBox error={setStatus.error} />}

      {open && p?.canMerge && <MergeBox repo={key} pr={pr} onDone={refresh} />}
      {open && perms && !p?.canMerge && <p className="text-sm text-muted">You do not have permission to merge this pull request.</p>}

      <div className="flex gap-1 overflow-x-auto border-b border-line" role="tablist">
        {tabs.map((t) => (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={tab === t}
            onClick={() => setTab(t)}
            className={`shrink-0 border-b-2 px-3 py-2 text-sm hover:bg-inset ${tab === t ? 'border-accent font-semibold' : 'border-transparent text-muted'}`}
          >
            {tabLabels[t]}
          </button>
        ))}
      </div>
      {tab === 'files' && <FilesChanged repo={key} pr={pr} />}
      {tab === 'merge' && <Analysis repo={key} pr={pr} />}
      {tab === 'findings' && <FindingsPanel repo={key} pr={pr} />}
    </div>
  )
}
