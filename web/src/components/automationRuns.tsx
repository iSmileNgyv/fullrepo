'use client'

import { lazy, Suspense } from 'react'
import Link from 'next/link'
import type { AutomationRun } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { docsUrl, findingsUrl } from '../lib/refs'
import { duration, automationKinds, RunStatusBadge, runTriggers } from './automationParts'
import { Spinner } from './ui'

const Markdown = lazy(() => import('./Markdown'))

export function RunOutputs({ repo, outputs }: { repo: string; outputs: AutomationRun['outputs'] }) {
  const findings = outputs?.findings ?? []
  const docs = outputs?.docs ?? []
  const reports = outputs?.reports ?? []
  if (findings.length + docs.length + reports.length === 0) return null
  return (
    <ul className="flex flex-wrap gap-x-4 gap-y-1 text-sm">
      {findings.map((id) => <li key={`f${id}`}><Link href={findingsUrl(repo, id)}>Finding #{id}</Link></li>)}
      {docs.map((id) => <li key={`d${id}`}><Link href={docsUrl(repo, id)}>Doc #{id}</Link></li>)}
      {reports.map((id) => <li key={`r${id}`}><Link href={docsUrl(repo, id)}>Report #{id}</Link></li>)}
    </ul>
  )
}

export function RunCard({ repo, run, name, canCancel, onCancel, cancelling }: {
  repo: string
  run: AutomationRun
  name: string
  canCancel: boolean
  onCancel: () => void
  cancelling: boolean
}) {
  const agent = run.claimedActor
    ? [run.claimedActor.kind, run.claimedActor.agent].filter(Boolean).join(' / ') || `user #${run.claimedActor.userId ?? '?'}`
    : null
  const open = run.status === 'pending' || run.status === 'running'
  return (
    <li className="space-y-2 border-b border-line p-3 last:border-b-0">
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <span className="font-medium wrap-anywhere">{name}</span>
        <RunStatusBadge status={run.status} />
        <span className="text-xs text-muted">#{run.id}</span>
        <span className="flex-1" />
        {canCancel && open && (
          <button type="button" className="rounded-md border border-line px-2 py-0.5 text-xs hover:bg-inset disabled:opacity-50" disabled={cancelling} onClick={onCancel}>
            Cancel
          </button>
        )}
      </div>
      <dl className="grid gap-x-6 gap-y-1 text-xs text-muted sm:grid-cols-2 lg:grid-cols-4">
        <div><dt className="inline">Trigger: </dt><dd className="inline text-fg">{runTriggers[run.trigger]}</dd></div>
        <div><dt className="inline">Agent: </dt><dd className="inline text-fg wrap-anywhere">{agent ?? '—'}</dd></div>
        <div><dt className="inline">Attempts: </dt><dd className="inline text-fg">{run.attempts}</dd></div>
        <div>
          <dt className="inline">Created: </dt>
          <dd className="inline text-fg"><time dateTime={run.createdAt} title={fullDate(run.createdAt)}>{timeAgo(run.createdAt)}</time></dd>
        </div>
        <div>
          <dt className="inline">Claimed: </dt>
          <dd className="inline text-fg">{run.claimedAt ? <time dateTime={run.claimedAt} title={fullDate(run.claimedAt)}>{timeAgo(run.claimedAt)}</time> : '—'}</dd>
        </div>
        <div>
          <dt className="inline">Finished: </dt>
          <dd className="inline text-fg">{run.finishedAt ? <time dateTime={run.finishedAt} title={fullDate(run.finishedAt)}>{timeAgo(run.finishedAt)}</time> : '—'}</dd>
        </div>
        <div><dt className="inline">Duration: </dt><dd className="inline text-fg">{duration(run.claimedAt, run.finishedAt) || '—'}</dd></div>
        {run.context?.pull && (
          <div><dt className="inline">Pull request: </dt><dd className="inline"><Link href={`/${encodeURIComponent(repo)}/pulls/${run.context.pull.id}`}>#{run.context.pull.id}</Link></dd></div>
        )}
      </dl>
      {run.status === 'pending' && (
        <p className="text-sm text-muted">Waiting for an agent — see docs/AUTOMATION.md</p>
      )}
      {run.error && (
        <p className="wrap-anywhere rounded-md border border-bad bg-bad-soft p-2 text-sm" role="alert"><strong>Error:</strong> {run.error}</p>
      )}
      {run.summary && (
        <div className="rounded-md border border-line p-2">
          <Suspense fallback={<Spinner />}><Markdown text={run.summary} /></Suspense>
        </div>
      )}
      <RunOutputs repo={repo} outputs={run.outputs} />
    </li>
  )
}

export function runName(run: AutomationRun, names: Map<number, string>): string {
  return run.automationName ?? names.get(run.automationId) ?? (run.automationKind ? automationKinds[run.automationKind] : `Automation #${run.automationId}`)
}
