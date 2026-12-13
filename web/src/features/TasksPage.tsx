'use client'

import { useState } from 'react'
import Link from 'next/link'
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { GitBranch, History, KeyRound, ListTodo, Search } from 'lucide-react'
import { useRepoCtx } from '../components/RepoLayout'
import { TaskFinishBadge } from '../components/taskParts'
import { authorLabel } from '../components/checkpointParts'
import { ErrorBox, PageHeader, Skeleton, Stat, StatusDot } from '../components/ui'
import { api } from '../lib/api'
import type { CheckpointBrief, TaskCursor, TaskSummary } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { repoPath, tasksUrl } from '../lib/refs'

const filters = [
  { key: 'all', label: 'All' },
  { key: 'active', label: 'Active' },
  { key: 'checkpoint', label: 'With checkpoint' },
  { key: 'finished', label: 'Finished' },
] as const
type Filter = (typeof filters)[number]['key']

function TaskState({ task }: { task: TaskSummary }) {
  if (task.finishStatus) return <TaskFinishBadge status={task.finishStatus} />
  return task.activeTokens > 0
    ? <StatusDot tone="good">In progress</StatusDot>
    : <StatusDot tone="idle">No active token</StatusDot>
}

export default function TasksPage() {
  const { key: repo, perms } = useRepoCtx()
  const [filter, setFilter] = useState<Filter>('all')
  const [query, setQuery] = useState('')
  const list = useInfiniteQuery({
    queryKey: ['tasks', repo, 'list'],
    initialPageParam: undefined as TaskCursor | undefined,
    queryFn: ({ pageParam }) => api.tasks(repo, { before: pageParam, limit: 50 }),
    getNextPageParam: (last) => last.nextBefore ?? undefined,
  })
  // The latest checkpoint of each task, newest first (the server answers with 50 at most).
  const checkpoints = useQuery({
    queryKey: ['checkpoints', repo, 'latest', 50],
    queryFn: () => api.checkpoints(repo, { limit: 50 }),
    retry: false,
  })
  const tasks = list.data?.pages.flatMap((page) => page.tasks) ?? []
  const byTask = new Map<string, CheckpointBrief>((checkpoints.data?.checkpoints ?? []).map((checkpoint) => [checkpoint.taskRef, checkpoint]))
  const q = query.trim().toLowerCase()
  const shown = tasks
    .filter((task) => filter === 'all'
      || (filter === 'active' && !task.finishStatus && task.activeTokens > 0)
      || (filter === 'finished' && !!task.finishStatus)
      || (filter === 'checkpoint' && byTask.has(task.taskRef)))
    .filter((task) => !q || task.taskRef.toLowerCase().includes(q) || task.branch.toLowerCase().includes(q))
  const loaded = list.isSuccess
  const partial = list.hasNextPage ? ' (loaded)' : ''

  return (
    <>
      <PageHeader
        title="Tasks & AI checkpoints"
        subtitle="Work given to AI clients through task tokens, and the handoff each client saved for the next one"
        actions={perms?.permissions.canPush && (
          <Link className="button" href={`${repoPath(repo)}/settings/task-tokens`}><KeyRound size={15} aria-hidden /> Task tokens</Link>
        )}
      />

      <div className="stat-strip" aria-label="Tasks summary">
        <Stat icon={ListTodo} label={`Tasks${partial}`} value={loaded ? tasks.length : undefined} />
        <Stat icon={KeyRound} label="In progress" value={loaded ? tasks.filter((task) => !task.finishStatus && task.activeTokens > 0).length : undefined}
          meta={loaded && `${tasks.reduce((sum, task) => sum + task.activeTokens, 0)} active tokens`} />
        <Stat icon={History} label="With a checkpoint" value={checkpoints.isError ? '—' : checkpoints.data ? byTask.size : undefined}
          meta={checkpoints.data?.checkpoints[0] && `Latest ${timeAgo(checkpoints.data.checkpoints[0].createdAt)}`} />
        <Stat label="Finished" value={loaded ? tasks.filter((task) => task.finishStatus).length : undefined}
          meta={loaded && `${tasks.filter((task) => task.finishStatus === 'failed').length} failed`} />
      </div>

      <section className="section" aria-label="Tasks">
        <div className="toolbar">
          <label className="toolbar-search">
            <Search size={15} aria-hidden />
            <input placeholder="Search task or branch…" value={query} onChange={(event) => setQuery(event.target.value)} aria-label="Search tasks" />
          </label>
          <div className="segmented" role="group" aria-label="Filter tasks">
            {filters.map(({ key, label }) => (
              <button key={key} type="button" aria-pressed={filter === key} onClick={() => setFilter(key)}>{label}</button>
            ))}
          </div>
        </div>
        {list.isPending ? <Skeleton label="Loading tasks" /> : list.isError && !list.data ? <ErrorBox error={list.error} /> : (
          <>
            <div className="dt-wrap">
              <table className="dt">
                <thead>
                  <tr>
                    <th scope="col">Task</th>
                    <th scope="col">Status</th>
                    <th scope="col">Checkpoint</th>
                    <th scope="col" className="hide-sm hide-md">Next action</th>
                    <th scope="col" className="num hide-sm hide-md">Tokens</th>
                    <th scope="col" className="num hide-sm">Last activity</th>
                  </tr>
                </thead>
                <tbody>
                  {shown.length === 0 ? (
                    <tr><td colSpan={6} className="empty-note">
                      {tasks.length === 0
                        ? <><strong>No tasks yet</strong>Start one with <code className="mono">fr task start</code> or create a task token.</>
                        : 'No tasks match these filters.'}
                    </td></tr>
                  ) : shown.map((task) => {
                    const checkpoint = byTask.get(task.taskRef)
                    return (
                      <tr key={task.taskRef}>
                        <td>
                          <Link className="dt-primary" href={tasksUrl(repo, task.taskRef)} prefetch={false}>
                            <span className="min-w-0">
                              <strong className="mono" style={{ fontSize: 13 }}>{task.taskRef}</strong>
                              <small className="mono"><GitBranch size={11} className="inline" aria-hidden /> {task.branch}</small>
                            </span>
                          </Link>
                        </td>
                        <td><TaskState task={task} /></td>
                        <td>
                          {checkpoint ? (
                            <span className="flex flex-col gap-0.5">
                              <span className="flex items-center gap-1.5"><span className="chip chip--mono chip--accent">v{checkpoint.version}</span><span className="text-[12px]">{authorLabel(checkpoint.author)}</span></span>
                              <span className="text-[12px] text-muted">{checkpoint.summary.remaining} remaining · {timeAgo(checkpoint.createdAt)}</span>
                            </span>
                          ) : <span className="text-hint">—</span>}
                        </td>
                        <td className="hide-sm hide-md" style={{ maxWidth: 360 }}>
                          {checkpoint?.summary.nextAction
                            ? <span className="line-clamp-2 text-[12.5px] text-muted" title={checkpoint.summary.nextAction}>{checkpoint.summary.nextAction}</span>
                            : <span className="text-hint">—</span>}
                        </td>
                        <td className="num hide-sm hide-md"><span title={`${task.activeTokens} active of ${task.tokens}`}>{task.activeTokens} / {task.tokens}</span></td>
                        <td className="num hide-sm text-muted">
                          {task.lastActivityAt
                            ? <time dateTime={task.lastActivityAt} title={fullDate(task.lastActivityAt)}>{timeAgo(task.lastActivityAt)}</time>
                            : '—'}
                        </td>
                      </tr>
                    )
                  })}
                </tbody>
              </table>
            </div>
            {list.isError && <ErrorBox error={list.error} />}
            <div className="dt-footer">
              <span>{shown.length} of {tasks.length} tasks{list.hasNextPage ? ' loaded' : ''}</span>
              {list.hasNextPage && (
                <button type="button" className="button button--sm" onClick={() => void list.fetchNextPage()} disabled={list.isFetching}>
                  {list.isFetchingNextPage ? 'Loading…' : 'Load more'}
                </button>
              )}
            </div>
            {checkpoints.data?.more && <p className="section-note">Checkpoints are shown for the 50 most recently saved tasks.</p>}
          </>
        )}
      </section>
    </>
  )
}
