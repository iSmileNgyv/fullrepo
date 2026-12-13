'use client'

import { useMemo, useState } from 'react'
import Link from 'next/link'
import { useQueries, useQuery } from '@tanstack/react-query'
import { GitBranch, Search } from 'lucide-react'
import { api } from '../../lib/api'
import type { CheckpointBrief, RepositoryInfo, TaskSummary } from '../../lib/api'
import { fullDate, timeAgo } from '../../lib/format'
import { tasksUrl } from '../../lib/refs'
import { ErrorBox, PageHeader, Skeleton, StatusDot } from '../../components/ui'
import { TaskFinishBadge } from '../../components/taskParts'
import { authorLabel } from '../../components/checkpointParts'
import { RepoLink, useRepoNames } from '../../components/runtimeParts'

/** Tasks and checkpoints are kept per repository: these pages read the most recently updated ones. */
export const FAN_OUT = 12

function useRecentRepositories() {
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const recent = useMemo(() => [...(repos.data ?? [])]
    .sort((a, b) => Date.parse(b.updatedAt ?? b.createdAt) - Date.parse(a.updatedAt ?? a.createdAt))
    .slice(0, FAN_OUT), [repos.data])
  return { repos, recent, total: repos.data?.length ?? 0 }
}

function useCheckpoints(recent: RepositoryInfo[]) {
  const answers = useQueries({
    queries: recent.map((repo) => ({
      queryKey: ['checkpoints', repo.key, 'latest', 50],
      queryFn: () => api.checkpoints(repo.key, { limit: 50 }),
      retry: false,
    })),
  })
  const rows = recent
    .flatMap((repo, index) => (answers[index]?.data?.checkpoints ?? []).map((checkpoint) => ({ ...checkpoint, repo: repo.key })))
    .sort((a, b) => Date.parse(b.createdAt) - Date.parse(a.createdAt))
  return { rows, ready: answers.every((answer) => !answer.isPending) }
}

function Scope({ total }: { total: number }) {
  return total > FAN_OUT
    ? <p className="section-note">Showing the {FAN_OUT} most recently updated of {total} repositories. Open a repository for all of its tasks.</p>
    : null
}

export function AccountTasks() {
  const { repos, recent, total } = useRecentRepositories()
  const tasks = useQueries({
    queries: recent.map((repo) => ({
      queryKey: ['tasks', repo.key, 'recent'],
      queryFn: () => api.tasks(repo.key, { limit: 20 }),
      retry: false,
    })),
  })
  const checkpoints = useCheckpoints(recent)
  const [query, setQuery] = useState('')
  const name = useRepoNames()
  const byTask = new Map(checkpoints.rows.map((row) => [`${row.repo}/${row.taskRef}`, row]))
  const rows: (TaskSummary & { repo: string })[] = recent
    .flatMap((repo, index) => (tasks[index]?.data?.tasks ?? []).map((task) => ({ ...task, repo: repo.key })))
    .sort((a, b) => Date.parse(b.lastActivityAt ?? '') - Date.parse(a.lastActivityAt ?? '') || 0)
  const q = query.trim().toLowerCase()
  const shown = rows.filter((task) => !q || `${task.repo} ${task.taskRef} ${task.branch}`.toLowerCase().includes(q))
  const ready = repos.isSuccess && tasks.every((answer) => !answer.isPending)

  return (
    <>
      <PageHeader title="Tasks" subtitle="Work given to AI clients through task tokens, across your repositories" />
      <div className="toolbar">
        <label className="toolbar-search">
          <Search size={15} aria-hidden />
          <input placeholder="Search repository, task or branch…" value={query} onChange={(event) => setQuery(event.target.value)} aria-label="Search tasks" />
        </label>
      </div>
      {repos.isError ? <ErrorBox error={repos.error} /> : !ready ? <Skeleton label="Loading tasks" /> : (
        <div className="dt-wrap">
          <table className="dt">
            <thead>
              <tr>
                <th scope="col">Task</th>
                <th scope="col" className="hide-sm">Repository</th>
                <th scope="col">Status</th>
                <th scope="col" className="hide-sm">Checkpoint</th>
                <th scope="col" className="num">Last activity</th>
              </tr>
            </thead>
            <tbody>
              {shown.length === 0 ? (
                <tr><td colSpan={5} className="empty-note">{rows.length === 0 ? <><strong>No tasks yet</strong>Start one with <code className="mono">fr task start</code>.</> : 'No tasks match this search.'}</td></tr>
              ) : shown.map((task) => {
                const checkpoint = byTask.get(`${task.repo}/${task.taskRef}`)
                return (
                  <tr key={`${task.repo}/${task.taskRef}`}>
                    <td className="fill">
                      <Link className="dt-primary" href={tasksUrl(task.repo, task.taskRef)} prefetch={false}>
                        <span className="min-w-0">
                          <strong className="mono" style={{ fontSize: 13 }}>{task.taskRef}</strong>
                          <small className="mono"><GitBranch size={11} className="inline" aria-hidden /> {task.branch}</small>
                        </span>
                      </Link>
                    </td>
                    <td className="hide-sm"><RepoLink repo={task.repo} name={name(task.repo)} /></td>
                    <td>{task.finishStatus ? <TaskFinishBadge status={task.finishStatus} /> : task.activeTokens > 0 ? <StatusDot tone="good">In progress</StatusDot> : <StatusDot tone="idle">No active token</StatusDot>}</td>
                    <td className="hide-sm">{checkpoint ? <span className="chip chip--mono chip--accent">v{checkpoint.version}</span> : <span className="text-hint">—</span>}</td>
                    <td className="num text-muted">{task.lastActivityAt ? <time dateTime={task.lastActivityAt} title={fullDate(task.lastActivityAt)}>{timeAgo(task.lastActivityAt)}</time> : '—'}</td>
                  </tr>
                )
              })}
            </tbody>
          </table>
        </div>
      )}
      <div className="dt-footer"><Scope total={total} /></div>
    </>
  )
}

export function AccountCheckpoints() {
  const { repos, recent, total } = useRecentRepositories()
  const { rows, ready } = useCheckpoints(recent)
  const name = useRepoNames()
  return (
    <>
      <PageHeader title="Checkpoints" subtitle="The latest handoff your AI clients saved for each task, so another client can continue it" />
      {repos.isError ? <ErrorBox error={repos.error} /> : !repos.isSuccess || !ready ? <Skeleton label="Loading checkpoints" /> : (
        <div className="dt-wrap">
          <table className="dt">
            <thead>
              <tr>
                <th scope="col">Task</th>
                <th scope="col" className="hide-sm">Next action</th>
                <th scope="col" className="hide-sm hide-md">Saved by</th>
                <th scope="col" className="num">Saved</th>
              </tr>
            </thead>
            <tbody>
              {rows.length === 0 ? (
                <tr><td colSpan={4} className="empty-note"><strong>No checkpoints</strong>AI clients save one with <code className="mono">save_checkpoint</code> after each milestone.</td></tr>
              ) : rows.map((checkpoint: CheckpointBrief & { repo: string }) => (
                <tr key={`${checkpoint.repo}-${checkpoint.id}`}>
                  <td>
                    <Link className="dt-primary" href={tasksUrl(checkpoint.repo, checkpoint.taskRef)} prefetch={false}>
                      <span className="min-w-0">
                        <strong className="mono" style={{ fontSize: 13 }}>{checkpoint.taskRef} <span className="chip chip--mono chip--accent">v{checkpoint.version}</span></strong>
                        <small>{name(checkpoint.repo)}{checkpoint.branch && ` · ${checkpoint.branch}`} · {checkpoint.summary.remaining} remaining</small>
                      </span>
                    </Link>
                  </td>
                  <td className="hide-sm fill"><span className="line-clamp-2 text-[13px] text-muted" title={checkpoint.summary.nextAction}>{checkpoint.summary.nextAction || '—'}</span></td>
                  <td className="hide-sm hide-md">{authorLabel(checkpoint.author)}</td>
                  <td className="num text-muted"><time dateTime={checkpoint.createdAt} title={fullDate(checkpoint.createdAt)}>{timeAgo(checkpoint.createdAt)}</time></td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
      <div className="dt-footer"><span>Your own checkpoints; others' are not visible.</span><Scope total={total} /></div>
    </>
  )
}
