'use client'

import { lazy, Suspense, useState } from 'react'
import type { ReactNode } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import {
  FindingActorLabel, FindingLocation, FindingSeverityBadge, FindingStatusBadge, findingCategories, findingStatuses,
} from '../components/findingParts'
import { useRepoCtx } from '../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, CommitLink, Empty, ErrorBox, input, Spinner } from '../components/ui'
import { api, ApiError } from '../lib/api'
import type { FindingDetail, FindingStatus } from '../lib/api'
import { fullDate, parseDate } from '../lib/format'
import { commitUrl, findingsUrl } from '../lib/refs'

const Markdown = lazy(() => import('../components/Markdown'))

function Field({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-xs text-muted">{label}</dt>
      <dd className="mt-0.5 wrap-anywhere">{children ?? '—'}</dd>
    </div>
  )
}

function FindingMetadata({ repo, finding }: { repo: string; finding: FindingDetail }) {
  const { createdBy } = finding
  return (
    <Box title="Details">
      <dl className="grid gap-3 p-3 text-sm sm:grid-cols-2 lg:grid-cols-3">
        <Field label="Category">{findingCategories[finding.category]}</Field>
        <Field label="Rule">{finding.rule}</Field>
        <Field label="Blocking">{finding.blocking ? 'Yes' : 'No'}</Field>
        <Field label="Branch"><span className="font-mono">{finding.branch}</span></Field>
        <Field label="Commit">
          <Link href={commitUrl(repo, finding.commitId)} className="font-mono text-xs">{finding.commitId}</Link>
        </Field>
        <Field label="File and lines"><FindingLocation repo={repo} finding={finding} /></Field>
        <Field label="Pull request">{finding.pullId === null ? null : `#${finding.pullId}`}</Field>
        <Field label="Fingerprint"><span className="font-mono text-xs">{finding.fingerprint}</span></Field>
        <Field label="Created at">{fullDate(finding.createdAt)}</Field>
        <Field label="Creator email">{createdBy.email}</Field>
        <Field label="Creator type">{createdBy.actorKind === 'ai' ? 'AI' : 'Human'}</Field>
        <Field label="Agent">{createdBy.agent}</Field>
        <Field label="Token">{createdBy.tokenName}</Field>
        <Field label="Status changed at">{finding.statusChangedAt ? fullDate(finding.statusChangedAt) : null}</Field>
        <Field label="Status reason"><span className="whitespace-pre-wrap">{finding.statusReason ?? '—'}</span></Field>
      </dl>
    </Box>
  )
}

function Reporters({ repo, finding }: { repo: string; finding: FindingDetail }) {
  return (
    <Box title={`Reporters (${finding.reporterCount})`}>
      {finding.reporters.length === 0 ? <Empty>No reporters.</Empty> : (
        <ul className="divide-y divide-line text-sm">
          {finding.reporters.map((reporter, index) => (
            <li key={index} className="flex flex-wrap items-center gap-x-3 gap-y-1 wrap-anywhere px-3 py-2">
              <FindingActorLabel actor={reporter} />
              {reporter.actorKind === 'ai' && <span className="text-muted">{reporter.email}</span>}
              <CommitLink repo={repo} id={reporter.commitId} />
              <time className="text-xs text-muted" dateTime={reporter.createdAt}>{fullDate(reporter.createdAt)}</time>
            </li>
          ))}
        </ul>
      )}
    </Box>
  )
}

function History({ history }: { history: FindingDetail['history'] }) {
  const events = [...history].sort((a, b) =>
    (parseDate(a.createdAt)?.getTime() ?? 0) - (parseDate(b.createdAt)?.getTime() ?? 0),
  )
  return (
    <Box title="Status history">
      {events.length === 0 ? <Empty>No status history.</Empty> : (
        <ol className="my-4 ml-5 mr-3 border-l border-line text-sm">
          {events.map((event, index) => (
            <li key={index} className="relative pb-4 pl-4 last:pb-0 before:absolute before:top-1.5 before:-left-1 before:size-2 before:rounded-full before:bg-accent">
              <div className="flex flex-wrap items-center gap-x-2 gap-y-1 wrap-anywhere">
                {event.fromStatus && <><FindingStatusBadge status={event.fromStatus} /><span aria-label="to">→</span></>}
                <FindingStatusBadge status={event.toStatus} />
                <FindingActorLabel actor={event.actor} />
                {event.actor.actorKind === 'ai' && event.actor.email && <span className="text-muted">{event.actor.email}</span>}
                <time className="text-xs text-muted" dateTime={event.createdAt}>{fullDate(event.createdAt)}</time>
              </div>
              <p className="mt-1 wrap-anywhere whitespace-pre-wrap">{event.reason}</p>
            </li>
          ))}
        </ol>
      )}
    </Box>
  )
}

function StatusForm({ repo, finding }: { repo: string; finding: FindingDetail }) {
  const client = useQueryClient()
  const [status, setStatus] = useState<FindingStatus | ''>('')
  const [reason, setReason] = useState('')
  const update = useMutation({
    mutationFn: (body: { status: FindingStatus; reason: string }) => api.updateFindingStatus(repo, finding.id, body),
    onSuccess: async () => {
      await client.invalidateQueries({ queryKey: ['findings', repo] })
      setStatus('')
      setReason('')
    },
  })
  const needsHuman = update.error instanceof ApiError
    && update.error.status === 403 && update.error.code === 'human_approval_required'
  const canSubmit = status && status !== finding.status && reason.trim().length > 0

  return (
    <Box title="Change status">
      <form
        className="space-y-3 p-3"
        onSubmit={(event) => {
          event.preventDefault()
          if (canSubmit && !update.isPending) update.mutate({ status, reason: reason.trim() })
        }}
      >
        <label className="block text-sm font-medium">
          New status
          <select className={`mt-1 block max-w-xs ${input}`} value={status === finding.status ? '' : status} onChange={(event) => setStatus(event.target.value as FindingStatus | '')} required disabled={update.isPending}>
            <option value="">Select a status</option>
            {Object.entries(findingStatuses).filter(([value]) => value !== finding.status).map(([value, label]) => (
              <option key={value} value={value}>{label}</option>
            ))}
          </select>
        </label>
        <label className="block text-sm font-medium">
          Reason
          <textarea className={`mt-1 block ${input}`} rows={3} required maxLength={2000} value={reason} onChange={(event) => setReason(event.target.value)} disabled={update.isPending} />
        </label>
        <button type="submit" className={btnPrimary} disabled={!canSubmit || update.isPending}>
          {update.isPending ? 'Updating…' : 'Update status'}
        </button>
        {update.isSuccess && <p role="status" className="text-sm text-good">Status updated.</p>}
      </form>
      {needsHuman
        ? <ErrorBox error={new Error('A human must approve closing this blocking finding. Use a human account to change its status.')} />
        : update.isError && <ErrorBox error={update.error} />}
    </Box>
  )
}

function FindingContent({ repo, finding, canPush }: { repo: string; finding: FindingDetail; canPush: boolean }) {
  const client = useQueryClient()
  const confirm = useMutation({
    mutationFn: () => api.confirmFinding(repo, finding.id),
    onSuccess: () => client.invalidateQueries({ queryKey: ['findings', repo] }),
  })

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 className="page-title wrap-anywhere">#{finding.id} {finding.title}</h1>
          <div className="mt-1 flex flex-wrap gap-2">
            <FindingSeverityBadge severity={finding.severity} />
            <FindingStatusBadge status={finding.status} />
            {finding.blocking && <Badge tone="bad">Blocking</Badge>}
          </div>
        </div>
        <div className="flex flex-wrap items-center gap-2">
          <button type="button" className={btn} onClick={() => confirm.mutate()} disabled={confirm.isPending || confirm.isSuccess}>
            {confirm.isPending ? 'Confirming…' : 'Confirm'}
          </button>
          {confirm.isSuccess && <span role="status" className="text-sm text-good">Confirmation recorded.</span>}
        </div>
      </div>
      {confirm.isError && <ErrorBox error={confirm.error} />}
      <FindingMetadata repo={repo} finding={finding} />
      <Box title="Description">
        {finding.description
          ? (
            <div className="overflow-x-auto p-3">
              <Suspense fallback={<Spinner />}>
                <Markdown text={finding.description} />
              </Suspense>
            </div>
          )
          : <Empty>No description.</Empty>}
      </Box>
      <Reporters repo={repo} finding={finding} />
      <History history={finding.history} />
      {canPush && <StatusForm repo={repo} finding={finding} />}
    </div>
  )
}

export default function FindingPage() {
  const { key: repo, perms } = useRepoCtx()
  const { id = '' } = useParams<{ id: string }>()
  const findingId = Number(id)
  const validId = /^\d+$/.test(id) && Number.isSafeInteger(findingId) && findingId > 0
  const detail = useQuery({
    queryKey: ['findings', repo, 'detail', findingId],
    queryFn: () => api.finding(repo, findingId),
    enabled: validId,
  })

  return (
    <div className="space-y-3">
      <Link href={findingsUrl(repo)} className="text-sm">← Findings</Link>
      {!validId ? <Empty>Finding not found.</Empty> : detail.isPending ? <Spinner /> : detail.isError ? (
        <ErrorBox error={detail.error} />
      ) : (
        <FindingContent key={`${repo}/${findingId}`} repo={repo} finding={detail.data} canPush={perms?.permissions.canPush === true} />
      )}
    </div>
  )
}
