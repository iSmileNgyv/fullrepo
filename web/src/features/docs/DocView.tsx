'use client'

import { lazy, Suspense, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { useQueryParams } from '../../lib/queryParams'
import { AlertTriangle } from 'lucide-react'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { api } from '../../lib/api'
import type { DocEvent, DocPage } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { docsUrl } from '../../lib/refs'
import { actorLabel } from './docParts'
import { StatsCard } from './StatsCard'

const Markdown = lazy(() => import('../../components/Markdown'))

function useInvalidateDocs(repo: string) {
  const client = useQueryClient()
  return () => client.invalidateQueries({ queryKey: ['docs', repo] })
}

function ReasonForm({ label, submit, pending, error, onDone }: {
  label: string
  submit: (reason: string) => void
  pending: boolean
  error: unknown
  onDone: () => void
}) {
  const [reason, setReason] = useState('')
  return (
    <form
      className="mt-2 space-y-2"
      onSubmit={(event) => {
        event.preventDefault()
        if (reason.trim() && !pending) submit(reason.trim())
      }}
    >
      <label className="block text-sm font-medium">
        Reason
        <textarea className={`mt-1 block ${input}`} rows={2} required maxLength={2000} value={reason} onChange={(e) => setReason(e.target.value)} disabled={pending} />
      </label>
      <div className="flex gap-2">
        <button type="submit" className={btnPrimary} disabled={pending || !reason.trim()}>{pending ? 'Saving…' : label}</button>
        <button type="button" className={btn} onClick={onDone} disabled={pending}>Cancel</button>
      </div>
      {error ? <ErrorBox error={error} /> : null}
    </form>
  )
}

function OutdatedBanner({ repo, page, canPush }: { repo: string; page: DocPage; canPush: boolean }) {
  const invalidate = useInvalidateDocs(repo)
  const [open, setOpen] = useState(false)
  const mark = useMutation({
    mutationFn: (reason: string) => api.setDocOutdated(repo, page.id, { outdated: false, reason }),
    onSuccess: async () => { await invalidate(); setOpen(false) },
  })
  return (
    <div className="rounded-md border border-warn p-3 text-sm" role="status">
      <div className="flex flex-wrap items-start gap-2">
        <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-warn" aria-hidden />
        <div className="min-w-0 flex-1 wrap-anywhere">
          <div className="font-medium">This page may be outdated</div>
          <div className="whitespace-pre-wrap">{page.outdatedReason}</div>
          {page.outdatedAt && <div className="text-xs text-muted" title={fullDate(page.outdatedAt)}>Flagged {timeAgo(page.outdatedAt)}</div>}
        </div>
        {canPush && !open && <button type="button" className={btn} onClick={() => setOpen(true)}>Mark as current</button>}
      </div>
      {open && <ReasonForm label="Mark as current" submit={(r) => mark.mutate(r)} pending={mark.isPending} error={mark.error} onDone={() => setOpen(false)} />}
    </div>
  )
}

function Paths({ repo, page, canPush }: { repo: string; page: DocPage; canPush: boolean }) {
  const invalidate = useInvalidateDocs(repo)
  const [editing, setEditing] = useState(false)
  const [text, setText] = useState('')
  const save = useMutation({
    mutationFn: (paths: string[]) => api.setDocPaths(repo, page.id, paths),
    onSuccess: async () => { await invalidate(); setEditing(false) },
  })
  const parsed = [...new Set(text.split('\n').map((l) => l.trim()).filter(Boolean))]
  return (
    <Box
      title="Bound paths"
      right={canPush && !editing && (
        <button type="button" className={btn} onClick={() => { setText(page.paths.join('\n')); setEditing(true) }}>Edit</button>
      )}
    >
      <div className="p-3 text-sm">
        {editing ? (
          <form
            className="space-y-2"
            onSubmit={(event) => { event.preventDefault(); if (!save.isPending) save.mutate(parsed) }}
          >
            <label className="block font-medium">
              Paths, one per line
              <textarea className={`mt-1 block font-mono ${input}`} rows={4} placeholder={'src/payments/\nREADME.md'} value={text} onChange={(e) => setText(e.target.value)} disabled={save.isPending} />
            </label>
            <p className="text-xs text-muted">A folder ends with a slash. When a bound path changes on the default branch, the page is flagged as outdated. Up to 50 paths.</p>
            <div className="flex gap-2">
              <button type="submit" className={btnPrimary} disabled={save.isPending || parsed.length > 50}>{save.isPending ? 'Saving…' : 'Save paths'}</button>
              <button type="button" className={btn} onClick={() => setEditing(false)} disabled={save.isPending}>Cancel</button>
            </div>
            {save.isError && <ErrorBox error={save.error} />}
          </form>
        ) : page.paths.length === 0 ? (
          <span className="text-muted">No paths bound.</span>
        ) : (
          <ul className="flex flex-wrap gap-2">
            {page.paths.map((p) => (
              <li key={p} className="rounded-full border border-line bg-subtle px-2 py-0.5 font-mono text-xs wrap-anywhere">{p}</li>
            ))}
          </ul>
        )}
      </div>
    </Box>
  )
}

function Versions({ repo, page, viewing }: { repo: string; page: DocPage; viewing: number | null }) {
  const versions = useQuery({ queryKey: ['docs', repo, 'versions', page.id], queryFn: () => api.docVersions(repo, page.id) })
  return (
    <Box title="Version history">
      {versions.isPending ? <Spinner /> : versions.isError ? <ErrorBox error={versions.error} /> : versions.data.versions.length === 0 ? <Empty>No versions.</Empty> : (
        <ul className="divide-y divide-line text-sm">
          {versions.data.versions.map((v, index) => {
            const latest = index === 0
            const active = viewing === null ? latest : viewing === v.version
            return (
              <li key={v.version} className={`px-3 py-2 wrap-anywhere ${active ? 'bg-inset' : ''}`}>
                <div className="flex flex-wrap items-center gap-2">
                  <Link href={latest ? docsUrl(repo, page.id) : docsUrl(repo, page.id, `?version=${v.version}`)} className="font-semibold">v{v.version}</Link>
                  {latest && <Badge tone="good">Current</Badge>}
                  <span className="text-muted">{actorLabel(v.author)}</span>
                  <time className="text-xs text-muted" dateTime={v.createdAt} title={fullDate(v.createdAt)}>{timeAgo(v.createdAt)}</time>
                </div>
                {v.message && <div className="mt-0.5 text-muted">{v.message}</div>}
              </li>
            )
          })}
        </ul>
      )}
    </Box>
  )
}

function Events({ repo, page }: { repo: string; page: DocPage }) {
  const events = useQuery({ queryKey: ['docs', repo, 'events', page.id], queryFn: () => api.docEvents(repo, page.id) })
  const who = (e: DocEvent) => actorLabel(e.actor ?? e.user ?? e.createdBy ?? null)
  return (
    <Box title="Events">
      {events.isPending ? <Spinner /> : events.isError ? <ErrorBox error={events.error} /> : events.data.events.length === 0 ? <Empty>No events.</Empty> : (
        <ul className="divide-y divide-line text-sm">
          {events.data.events.map((e, index) => (
            <li key={e.id ?? index} className="px-3 py-2 wrap-anywhere">
              <div className="flex flex-wrap items-center gap-2">
                <Badge tone={e.kind === 'outdated' ? 'warn' : e.kind === 'archived' ? 'bad' : 'neutral'}>{e.kind}</Badge>
                <span className="text-muted">{who(e)}</span>
                <time className="text-xs text-muted" dateTime={e.createdAt} title={fullDate(e.createdAt)}>{timeAgo(e.createdAt)}</time>
              </div>
              <p className="mt-0.5 whitespace-pre-wrap">{e.reason}</p>
            </li>
          ))}
        </ul>
      )}
    </Box>
  )
}

function Archive({ repo, page }: { repo: string; page: DocPage }) {
  const invalidate = useInvalidateDocs(repo)
  const [open, setOpen] = useState(false)
  const [confirmed, setConfirmed] = useState(false)
  const archive = useMutation({
    mutationFn: (reason: string) => api.archiveDoc(repo, page.id, reason),
    onSuccess: invalidate,
  })
  if (page.archived) return null
  return (
    <Box title="Archive">
      <div className="p-3 text-sm">
        {!open ? (
          <button type="button" className={btn} onClick={() => setOpen(true)}>Archive page…</button>
        ) : (
          <div>
            <p className="text-muted">Archived pages are hidden from lists. History is kept.</p>
            <label className="mt-2 flex items-center gap-2">
              <input type="checkbox" checked={confirmed} onChange={(e) => setConfirmed(e.target.checked)} />
              I understand this page will be hidden
            </label>
            {confirmed && (
              <ReasonForm label="Archive page" submit={(r) => archive.mutate(r)} pending={archive.isPending} error={archive.error} onDone={() => { setOpen(false); setConfirmed(false) }} />
            )}
            {!confirmed && <button type="button" className={`${btn} mt-2`} onClick={() => setOpen(false)}>Cancel</button>}
          </div>
        )}
      </div>
    </Box>
  )
}

export default function DocView() {
  const { key: repo, perms } = useRepoCtx()
  const { id = '' } = useParams<{ id: string }>()
  const [search] = useQueryParams()
  const pageId = Number(id)
  const validId = /^\d+$/.test(id) && Number.isSafeInteger(pageId) && pageId > 0
  const versionParam = Number(search.get('version'))
  const version = Number.isInteger(versionParam) && versionParam > 0 ? versionParam : null
  const canPush = perms?.permissions.canPush === true
  const detail = useQuery({
    queryKey: ['docs', repo, 'page', pageId, version],
    queryFn: () => api.doc(repo, pageId, version ?? undefined),
    enabled: validId,
  })

  if (!validId) return <Empty>Page not found.</Empty>
  if (detail.isPending) return <Spinner />
  if (detail.isError) return <ErrorBox error={detail.error} />
  const page = detail.data
  const old = version !== null

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div className="min-w-0">
          <h1 className="page-title wrap-anywhere">{page.title}</h1>
          <div className="mt-1 flex flex-wrap items-center gap-2 text-sm text-muted">
            <Badge>v{page.version}</Badge>
            {page.outdated && <Badge tone="warn">Outdated</Badge>}
            {page.archived && <Badge tone="bad">Archived</Badge>}
            <span className="wrap-anywhere">Updated by {actorLabel(page.updatedBy)}</span>
            <time dateTime={page.updatedAt} title={fullDate(page.updatedAt)}>{timeAgo(page.updatedAt)}</time>
          </div>
        </div>
        {canPush && !page.archived && !old && (
          <Link href={docsUrl(repo, page.id, '/edit')} className={`${btn} hover:no-underline`}>Edit</Link>
        )}
      </div>
      {old && (
        <div className="rounded-md border border-line bg-subtle p-3 text-sm" role="status">
          You are viewing an old version (v{version}) read-only.{' '}
          <Link href={docsUrl(repo, page.id)}>Back to the current version</Link>
        </div>
      )}
      {page.outdated && !old && !page.archived && <OutdatedBanner repo={repo} page={page} canPush={canPush} />}
      {page.stats && <StatsCard stats={page.stats} />}
      <Box>
        <div className="overflow-x-auto p-3">
          {page.content.trim() ? (
            <Suspense fallback={<Spinner />}><Markdown text={page.content} /></Suspense>
          ) : <span className="text-muted">This page is empty.</span>}
        </div>
      </Box>
      <Paths repo={repo} page={page} canPush={canPush && !page.archived && !old} />
      <Versions repo={repo} page={page} viewing={old ? version : null} />
      <Events repo={repo} page={page} />
      {canPush && !old && <Archive repo={repo} page={page} />}
    </div>
  )
}
