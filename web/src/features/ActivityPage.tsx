'use client'

import { useRef, useState } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { api, ApiError } from '../lib/api'
import type { AuditEvent, AuditOutcome, AuditQuery } from '../lib/api'
import { useRepoCtx } from '../components/RepoLayout'
import { Badge, Box, btn, Empty, ErrorBox, input, Spinner } from '../components/ui'
import { fullDate, timeAgo } from '../lib/format'

const ACTIONS = [
  'repo.read',
  'repo.write',
  'push',
  'commit.create',
  'branch.create',
  'branch.delete',
  'tag.create',
  'tag.delete',
  'merge',
  'token.create',
  'token.revoke',
]

function Stat({ label, value, bad }: { label: string; value: number; bad?: boolean }) {
  return (
    <div className="rounded-md border border-line p-3">
      <div className="text-xs text-muted">{label}</div>
      <div className={`text-2xl font-semibold ${bad && value > 0 ? 'text-bad' : ''}`}>{value}</div>
    </div>
  )
}

function Forbidden({ error }: { error: unknown }) {
  if (error instanceof ApiError && error.status === 403) {
    return (
      <Box>
        <Empty>You need manage access on this repository to see AI activity.</Empty>
      </Box>
    )
  }
  return <ErrorBox error={error} />
}

function Summary({ repo }: { repo: string }) {
  const q = useQuery({ queryKey: ['audit-summary', repo, 7], queryFn: () => api.auditSummary(repo, 7) })
  if (q.isPending) return <Spinner />
  if (q.isError) return <Forbidden error={q.error} />
  const s = q.data
  return (
    <div className="space-y-4">
      <div className="grid grid-cols-3 gap-3">
        <Stat label="Events (7 days)" value={s.total} />
        <Stat label="By AI" value={s.ai} />
        <Stat label="Blocked" value={s.blocked} bad />
      </div>
      <Box title="Agents">
        {s.agents.length === 0 ? (
          <Empty>No AI activity in the last 7 days.</Empty>
        ) : (
          <div className="overflow-x-auto">
            <table className="w-full text-sm">
              <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
                <tr>
                  {['Agent', 'Tokens', 'Events', 'Blocked', 'Last seen'].map((h) => (
                    <th key={h} className="whitespace-nowrap px-3 py-1.5 font-medium">
                      {h}
                    </th>
                  ))}
                </tr>
              </thead>
              <tbody>
                {s.agents.map((a, i) => (
                  <tr key={a.agent ?? `none-${i}`} className="border-b border-line last:border-b-0">
                    <td className="px-3 py-2">{a.agent ?? <span className="text-muted">unspecified</span>}</td>
                    <td className="px-3 py-2">{a.tokens}</td>
                    <td className="px-3 py-2">{a.events}</td>
                    <td className={`px-3 py-2 ${a.blocked > 0 ? 'text-bad' : ''}`}>{a.blocked}</td>
                    <td className="whitespace-nowrap px-3 py-2" title={fullDate(a.lastSeenAt)}>
                      {a.lastSeenAt ? timeAgo(a.lastSeenAt) : '-'}
                    </td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        )}
      </Box>
    </div>
  )
}

function Details({ details }: { details: AuditEvent['details'] }) {
  if (!details) return null
  const paths = Array.isArray(details.paths) ? (details.paths as unknown[]) : null
  const rest = Object.entries(details).filter(([k, v]) => k !== 'paths' && v !== null && v !== undefined && v !== '')
  if (!paths && rest.length === 0) return null
  const fmt = (v: unknown) => {
    const t = typeof v === 'object' ? JSON.stringify(v) : String(v)
    return t.length > 60 ? `${t.slice(0, 57)}...` : t
  }
  return (
    <div className="mt-1 space-y-0.5 text-xs text-muted">
      {paths && (
        <div className="font-mono">
          {paths.slice(0, 5).map((p) => (
            <div key={String(p)} className="break-all">
              {String(p)}
            </div>
          ))}
          {paths.length > 5 && <div>+{paths.length - 5} more</div>}
        </div>
      )}
      {rest.length > 0 && (
        <div className="break-all">
          {rest
            .slice(0, 6)
            .map(([k, v]) => `${k}: ${fmt(v)}`)
            .join(', ')}
        </div>
      )}
    </div>
  )
}

function EventRow({ e, index, measure }: {
  e: AuditEvent
  index: number
  measure?: (element: HTMLTableRowElement | null) => void
}) {
  return (
    <tr ref={measure} data-index={index} aria-rowindex={index + 2} className="border-b border-line align-top last:border-b-0">
      <td className="whitespace-nowrap px-3 py-2" title={fullDate(e.occurredAt)}>
        {timeAgo(e.occurredAt)}
      </td>
      <td className="px-3 py-2">
        {e.actorKind === 'ai' ? <Badge tone="accent">{e.agent ?? 'AI'}</Badge> : <Badge>human</Badge>}
        {e.userEmail && <div className="mt-1 text-xs text-muted">{e.userEmail}</div>}
        {(e.tokenName || e.tokenPrefix) && (
          <div className="text-xs text-muted">
            {e.tokenName}
            {e.tokenPrefix && <span className="ml-1 font-mono">{e.tokenPrefix}…</span>}
          </div>
        )}
      </td>
      <td className="whitespace-nowrap px-3 py-2 font-mono text-xs">{e.action}</td>
      <td className="max-w-[24rem] break-all px-3 py-2 font-mono text-xs">{e.target ?? '-'}</td>
      <td className="px-3 py-2">
        <Badge tone={e.outcome === 'blocked' ? 'bad' : e.outcome === 'failed' ? 'warn' : 'good'}>{e.outcome}</Badge>
      </td>
      <td className="px-3 py-2 text-xs">
        {e.reason ?? '-'}
        <Details details={e.details} />
      </td>
    </tr>
  )
}

function EventTable({ events }: { events: AuditEvent[] }) {
  const viewport = useRef<HTMLDivElement>(null)
  const large = events.length > 150
  const virtual = useVirtualizer({
    count: events.length,
    getScrollElement: () => viewport.current,
    estimateSize: () => 62,
    getItemKey: (i) => events[i].id,
    enabled: large,
    overscan: 12,
  })
  const items = virtual.getVirtualItems()
  const gap = (height: number) => <tr aria-hidden><td colSpan={6} style={{ height }} /></tr>

  return (
    <div ref={viewport} className={`overflow-auto ${large ? 'max-h-[65vh]' : ''}`} tabIndex={0} aria-label="Audit events">
      <table className="w-full min-w-[720px] table-fixed text-sm" aria-rowcount={events.length + 1}>
        <thead className="sticky top-0 z-1 bg-subtle text-left text-xs text-muted shadow-[0_1px_var(--line)]">
          <tr>
            {['Time', 'Actor', 'Action', 'Target', 'Outcome', 'Reason'].map((label, i) => (
              <th key={label} className="px-3 py-2 font-medium" style={{ width: [12, 17, 16, 20, 11, 24][i] + '%' }}>{label}</th>
            ))}
          </tr>
        </thead>
        <tbody>
          {large && gap(items[0]?.start ?? 0)}
          {large
            ? items.map(({ index }) => <EventRow key={events[index].id} e={events[index]} index={index} measure={virtual.measureElement} />)
            : events.map((e, index) => <EventRow key={e.id} e={e} index={index} />)}
          {large && gap(virtual.getTotalSize() - (items.at(-1)?.end ?? 0))}
        </tbody>
      </table>
    </div>
  )
}

export default function ActivityPage() {
  const { key, perms } = useRepoCtx()
  const [actor, setActor] = useState<'ai' | 'human' | ''>('ai')
  const [outcome, setOutcome] = useState<AuditOutcome | ''>('')
  const [action, setAction] = useState('')

  const list = useInfiniteQuery({
    queryKey: ['audit', key, actor, outcome, action],
    initialPageParam: undefined as number | undefined,
    queryFn: ({ pageParam }) => {
      const q: AuditQuery = { limit: 50, before: pageParam }
      if (actor) q.actor = actor
      if (outcome) q.outcome = outcome
      if (action) q.action = action
      return api.audit(key, q)
    },
    getNextPageParam: (last) => last.nextBefore ?? undefined,
  })

  if (perms && !perms.permissions.canManageRepo) {
    return (
      <Box>
        <Empty>You need manage access on this repository to see AI activity.</Empty>
      </Box>
    )
  }

  const events = list.data?.pages.flatMap((p) => p.events) ?? []

  return (
    <div className="space-y-6">
      <div>
        <h1 className="page-title">AI activity</h1>
        <p className="text-sm text-muted">What AI agents and people did through tokens, including blocked attempts.</p>
      </div>
      <Summary repo={key} />
      <Box
        title="Events"
        right={
          <div className="flex flex-wrap justify-end gap-2">
            <select className={`${input} w-auto`} value={actor} onChange={(e) => setActor(e.target.value as typeof actor)} aria-label="Actor">
              <option value="ai">AI</option>
              <option value="human">Human</option>
              <option value="">All actors</option>
            </select>
            <select className={`${input} w-auto`} value={outcome} onChange={(e) => setOutcome(e.target.value as typeof outcome)} aria-label="Outcome">
              <option value="">All outcomes</option>
              <option value="allowed">Allowed</option>
              <option value="blocked">Blocked</option>
              <option value="failed">Failed</option>
            </select>
            <select className={`${input} w-auto max-w-full`} value={action} onChange={(e) => setAction(e.target.value)} aria-label="Action">
              <option value="">All actions</option>
              {ACTIONS.map((a) => (
                <option key={a} value={a}>
                  {a}
                </option>
              ))}
            </select>
          </div>
        }
      >
        {list.isPending ? (
          <Spinner />
        ) : list.isError ? (
          <Forbidden error={list.error} />
        ) : events.length === 0 ? (
          <Empty>No events match these filters.</Empty>
        ) : (
          <>
            <EventTable key={JSON.stringify([key, actor, outcome, action])} events={events} />
            {list.hasNextPage && (
              <div className="border-t border-line p-3 text-center">
                <button type="button" className={btn} onClick={() => void list.fetchNextPage()} disabled={list.isFetchingNextPage}>
                  {list.isFetchingNextPage ? 'Loading…' : 'Load more'}
                </button>
              </div>
            )}
          </>
        )}
      </Box>
    </div>
  )
}
