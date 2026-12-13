'use client'

import { useState } from 'react'
import Link from 'next/link'
import { useInfiniteQuery } from '@tanstack/react-query'
import { Box as BoxIcon, Cpu, GitBranch } from 'lucide-react'
import { api } from '../../lib/api'
import type { Workspace } from '../../lib/api'
import { fullDate, shortId, timeAgo } from '../../lib/format'
import { ErrorBox, PageHeader, Skeleton } from '../../components/ui'
import { RepoLink, RuntimeOff, WorkspaceState, runtimeUnavailable, useRepoNames, workspaceTitle, workspaceUrl } from '../../components/runtimeParts'

const filters = [
  { key: 'open', label: 'Open' },
  { key: 'closed', label: 'Closed' },
  { key: '', label: 'All' },
] as const

/** Workspaces of the signed-in person: all repositories, or one when `repo` is given. */
export default function WorkspacesPage({ repo }: { repo?: string }) {
  const [status, setStatus] = useState<(typeof filters)[number]['key']>('open')
  const list = useInfiniteQuery({
    queryKey: ['workspaces', repo ?? '*', status],
    initialPageParam: undefined as string | undefined,
    queryFn: ({ pageParam }) => repo
      ? api.repoWorkspaces(repo, { status: status || undefined, before: pageParam, limit: 25 })
      : api.workspaces({ status: status || undefined, before: pageParam, limit: 25 }),
    getNextPageParam: (last) => last.nextBefore ?? undefined,
    retry: false,
  })
  const name = useRepoNames()
  const rows: Workspace[] = list.data?.pages.flatMap((page) => page.workspaces) ?? []

  return (
    <>
      <PageHeader
        title="Workspaces"
        subtitle={repo
          ? 'Your sandbox and native workspaces for this repository'
          : 'Your sandbox and native workspaces across repositories, newest first'}
      />
      <div className="toolbar">
        <div className="segmented" role="group" aria-label="Workspace state">
          {filters.map(({ key, label }) => (
            <button key={label} type="button" aria-pressed={status === key} onClick={() => setStatus(key)}>{label}</button>
          ))}
        </div>
      </div>
      {list.isPending ? <Skeleton label="Loading workspaces" /> : list.isError && !list.data ? (
        runtimeUnavailable(list.error) ? <div className="panel"><RuntimeOff /></div> : <ErrorBox error={list.error} />
      ) : (
        <>
          <div className="dt-wrap">
            <table className="dt">
              <thead>
                <tr>
                  <th scope="col">Workspace</th>
                  <th scope="col">Status</th>
                  {!repo && <th scope="col" className="hide-sm">Repository</th>}
                  <th scope="col" className="hide-sm">Source</th>
                  <th scope="col" className="hide-sm hide-md">Device</th>
                  <th scope="col" className="num">Created</th>
                </tr>
              </thead>
              <tbody>
                {rows.length === 0 ? (
                  <tr><td colSpan={6} className="empty-note">
                    <strong>No {status || ''} workspaces</strong>AI clients create them with <code className="mono">create_workspace</code> on one of your devices.
                  </td></tr>
                ) : rows.map((workspace) => {
                  const key = workspace.repository ?? repo!
                  return (
                    <tr key={workspace.id}>
                      <td className="fill">
                        <Link className="dt-primary" href={workspaceUrl(key, workspace.id)} prefetch={false}>
                          <span className="mark"><BoxIcon size={15} aria-hidden /></span>
                          <span className="min-w-0">
                            <strong>{workspaceTitle(workspace)}</strong>
                            <small>
                              {!repo && `${name(key)} · `}{workspace.backend === 'native' ? 'Native' : 'Sandbox'}
                              {workspace.project && ` · ${workspace.project}`}
                              {workspace.byTaskToken && ' · task token'}
                              {workspace.error && ` · ${workspace.error}`}{' · '}<span className="mono">{workspace.id}</span>
                            </small>
                          </span>
                        </Link>
                      </td>
                      <td><WorkspaceState workspace={workspace} /></td>
                      {!repo && <td className="hide-sm"><RepoLink repo={key} name={name(key)} /></td>}
                      <td className="hide-sm">
                        <span className="status mono text-muted">
                          <GitBranch size={12} aria-hidden />
                          {workspace.source.branch ?? workspace.source.ref ?? '—'}
                          {workspace.source.commit && <span className="text-hint">@{shortId(workspace.source.commit)}</span>}
                        </span>
                      </td>
                      <td className="hide-sm hide-md">
                        <span className="status"><Cpu size={12} className="text-hint" aria-hidden />{workspace.runner.name}
                          <span className={`dot ${workspace.runner.status === 'online' ? 'dot--good' : ''}`} title={workspace.runner.status} /></span>
                      </td>
                      <td className="num text-muted"><time dateTime={workspace.createdAt} title={fullDate(workspace.createdAt)}>{timeAgo(workspace.createdAt)}</time></td>
                    </tr>
                  )
                })}
              </tbody>
            </table>
          </div>
          {list.isError && <ErrorBox error={list.error} />}
          <div className="dt-footer">
            <span>{rows.length} {rows.length === 1 ? 'workspace' : 'workspaces'}{list.hasNextPage ? ' loaded' : ''}</span>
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
