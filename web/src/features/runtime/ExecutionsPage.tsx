'use client'

import { useState } from 'react'
import Link from 'next/link'
import { useSearchParams } from 'next/navigation'
import { useInfiniteQuery } from '@tanstack/react-query'
import { SquareTerminal } from 'lucide-react'
import { api } from '../../lib/api'
import type { Execution } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { ExecutionState, RepoLink, RuntimeOff, duration, executionUrl, runtimeUnavailable, useRepoNames, workspaceUrl } from '../../components/runtimeParts'

const filters = [
  { key: '', label: 'All' },
  { key: 'active', label: 'Running' },
  { key: 'finished', label: 'Finished' },
  { key: 'failed', label: 'Failed' },
] as const

/** Commands run in the signed-in person's workspaces: all repositories, or one when `repo` is given. */
export default function ExecutionsPage({ repo }: { repo?: string }) {
  const [status, setStatus] = useState<(typeof filters)[number]['key']>('')
  const workspaceId = useSearchParams().get('workspace') ?? undefined
  const list = useInfiniteQuery({
    queryKey: ['executions', repo ?? '*', status, workspaceId],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) => {
      const q = { status: status || undefined, workspaceId, before: pageParam, limit: 25 }
      return repo ? api.repoExecutions(repo, q) : api.executions(q)
    },
    getNextPageParam: (last) => last.nextBefore ?? undefined,
    refetchInterval: (query) => query.state.data?.pages.some((page) => page.executions.some((item) => item.status === 'running')) ? 5000 : false,
    retry: false,
  })
  const name = useRepoNames()
  const rows: Execution[] = list.data?.pages.flatMap((page) => page.executions) ?? []

  return (
    <>
      <PageHeader
        title="Executions"
        subtitle={repo ? 'Commands run in your workspaces of this repository' : 'Commands run in your workspaces, newest first; running ones refresh every 5 seconds'}
      />
      <div className="toolbar">
        <div className="segmented" role="group" aria-label="Execution state">
          {filters.map(({ key, label }) => (
            <button key={label} type="button" aria-pressed={status === key} onClick={() => setStatus(key)}>{label}</button>
          ))}
        </div>
        {workspaceId && <span className="chip chip--mono">workspace {workspaceId}<Link href="?" aria-label="Show all workspaces" className="ml-1">×</Link></span>}
      </div>
      {list.isPending ? <Skeleton label="Loading executions" /> : list.isError && !list.data ? (
        runtimeUnavailable(list.error) ? <div className="panel"><RuntimeOff /></div> : <ErrorBox error={list.error} />
      ) : (
        <>
          <div className="dt-wrap">
            <table className="dt">
              <thead>
                <tr>
                  <th scope="col">Command</th>
                  <th scope="col">Status</th>
                  {!repo && <th scope="col" className="hide-sm">Repository</th>}
                  <th scope="col" className="hide-sm hide-md">Workspace</th>
                  <th scope="col" className="num hide-sm">Duration</th>
                  <th scope="col" className="num">Started</th>
                </tr>
              </thead>
              <tbody>
                {rows.length === 0 ? (
                  <tr><td colSpan={6} className="empty-note"><strong>No executions</strong>Commands appear here when an AI client runs them in a workspace.</td></tr>
                ) : rows.map((execution) => {
                  const key = execution.repository ?? repo!
                  return (
                    <tr key={execution.id}>
                      <td className="fill">
                        <Link className="dt-primary" href={executionUrl(key, execution.id)} prefetch={false}>
                          <span className="mark"><SquareTerminal size={15} aria-hidden /></span>
                          <span className="min-w-0">
                            <strong className="mono block truncate" style={{ fontSize: 12.5 }} title={execution.command}>{execution.command}</strong>
                            <small>{!repo && `${name(key)} · `}{execution.id}{execution.pty && ' · terminal'}{execution.workingDirectory && ` · ${execution.workingDirectory}`}</small>
                          </span>
                        </Link>
                      </td>
                      <td><ExecutionState execution={execution} /></td>
                      {!repo && <td className="hide-sm"><RepoLink repo={key} name={name(key)} /></td>}
                      <td className="hide-sm hide-md"><Link className="mono text-[12px]" href={workspaceUrl(key, execution.workspaceId)}>{execution.workspaceId}</Link></td>
                      <td className="num hide-sm text-muted">{execution.status === 'running' ? '—' : duration(execution.durationMs)}</td>
                      <td className="num text-muted"><time dateTime={execution.createdAt} title={fullDate(execution.createdAt)}>{timeAgo(execution.createdAt)}</time></td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
          {list.isError && <ErrorBox error={list.error} />}
          <div className="dt-footer">
            <span>{rows.length} {rows.length === 1 ? 'execution' : 'executions'}{list.hasNextPage ? ' loaded' : ''}</span>
            {list.hasNextPage && (
              <button type="button" className="button button--sm" disabled={list.isFetching} onClick={() => void list.fetchNextPage()}>
                {list.isFetchingNextPage ? 'Loading…' : 'Load more'}
              </button>
            )}
          </div>
        </>
      )}
    </>
  )
}
