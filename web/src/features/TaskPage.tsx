'use client'

import { useQuery } from '@tanstack/react-query'
import Link from 'next/link'
import { useParams } from 'next/navigation'
import { FindingsTable } from '../components/findingParts'
import { PullStatusBadge } from '../components/pullParts'
import { useRepoCtx } from '../components/RepoLayout'
import { TaskTokenStatusBadge } from '../components/taskParts'
import { Badge, Empty, ErrorBox, PageHeader, Spinner } from '../components/ui'
import { Collapsible } from '../components/runtimeParts'
import { CheckpointPanel } from '../components/checkpointParts'
import { api, ApiError } from '../lib/api'
import type { AuditEvent, TaskDetail, TaskToken } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { compareUrl, docsUrl, isTaskRef, pullsUrl, repoPath, tasksUrl, treeUrl } from '../lib/refs'

function TaskTokens({ repo, tokens }: { repo: string; tokens: TaskToken[] }) {
  return (
    <Collapsible
      title="Tokens"
      meta={tokens.length > 0 && <Link href={`${repoPath(repo)}/settings/task-tokens`}>Settings</Link>}
    >
      {tokens.length === 0 ? <Empty>No tokens are visible to you for this task.</Empty> : (
        <div className="overflow-x-auto">
          <table className="w-full text-sm" aria-label="Task tokens">
            <thead className="border-b border-line bg-subtle text-left text-xs text-muted">
              <tr>
                {['Name', 'Status', 'Expires', 'Writable paths'].map((heading) => (
                  <th key={heading} scope="col" className="whitespace-nowrap px-3 py-1.5 font-medium">{heading}</th>
                ))}
              </tr>
            </thead>
            <tbody>
              {tokens.map((token) => (
                <tr key={token.id} className="border-b border-line align-top last:border-b-0">
                  <td className="min-w-28 wrap-anywhere px-3 py-2">
                    {token.name}
                    <div className="text-xs text-muted">{token.ownerEmail}</div>
                  </td>
                  <td className="px-3 py-2"><TaskTokenStatusBadge token={token} /></td>
                  <td className="whitespace-nowrap px-3 py-2">
                    <time dateTime={token.expiresAt}>{fullDate(token.expiresAt)}</time>
                  </td>
                  <td className="min-w-32 px-3 py-2">
                    <ul className="wrap-anywhere font-mono text-xs">
                      {token.writablePaths.map((path) => <li key={path}>{path}</li>)}
                    </ul>
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      )}
    </Collapsible>
  )
}

function BlockedAttempts({ events }: { events: AuditEvent[] }) {
  return (
    <Collapsible title="Blocked attempts">
      {events.length === 0 ? <Empty>No blocked attempts.</Empty> : (
        <ul className="divide-y divide-line text-sm">
          {events.map((event) => {
            const paths = event.details?.paths
            return (
              <li key={event.id} className="space-y-1 wrap-anywhere p-3">
                <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
                  <code className="text-xs">{event.action}</code>
                  <time className="text-xs text-muted" dateTime={event.occurredAt}>{fullDate(event.occurredAt)}</time>
                </div>
                {event.reason && <p>{event.reason}</p>}
                {Array.isArray(paths) && (
                  <ul className="font-mono text-xs text-muted">
                    {paths.filter((path): path is string => typeof path === 'string').map((path, index) => (
                      <li key={index}>{path}</li>
                    ))}
                  </ul>
                )}
              </li>
            )
          })}
        </ul>
      )}
    </Collapsible>
  )
}

function TaskContent({ repo, task }: { repo: string; task: TaskDetail }) {
  const { changes } = task
  return (
    <div className="stack">
      <PageHeader
        eyebrow={<><Link href={tasksUrl(repo)} className="link-quiet">Tasks</Link><span className="text-hint">/</span><span>Task</span></>}
        title={<span className="mono" style={{ fontSize: 'inherit' }}>{task.taskRef}</span>}
        subtitle={<Link href={treeUrl(repo, task.branch)} className="mono">{task.branch}</Link>}
        actions={<Link href={compareUrl(repo, task.defaultBranch, task.branch)} className="button button--primary">Compare changes</Link>}
      />
      {task.checkpoint ? <CheckpointPanel repo={repo} taskRef={task.taskRef} latestVersion={task.checkpoint.version} /> : (
        <section className="panel"><p className="empty-note"><strong>No checkpoint for this task</strong>An AI client saves one with <code className="mono">save_checkpoint</code>; another client then continues from it with <code className="mono">get_checkpoint</code>.</p></section>
      )}
      <div className="grid-2">
      <TaskTokens repo={repo} tokens={task.tokens} />
      <Collapsible title="Changed files">
        {changes.truncated && (
          <p className="border-b border-line px-3 py-2 text-sm text-muted">Showing the first {changes.files.length} changed files.</p>
        )}
        {changes.files.length === 0 ? <Empty>No changed files.</Empty> : (
          <ul className="divide-y divide-line text-sm">
            {changes.files.map((file) => (
              <li key={file.path} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                <Badge>{file.change}</Badge>
                <code className="wrap-anywhere text-xs">{file.path}</code>
              </li>
            ))}
          </ul>
        )}
      </Collapsible>
      </div>
      <div className="grid-2">
      <BlockedAttempts events={task.blocked} />
      <Collapsible title="Findings">
        {task.findings.length === 0 ? <Empty>No findings.</Empty> : <FindingsTable repo={repo} findings={task.findings} />}
      </Collapsible>
      <Collapsible title="Pull requests">
        {task.pulls.length === 0 ? <Empty>No pull requests.</Empty> : (
          <ul className="divide-y divide-line text-sm">
            {task.pulls.map((pull) => (
              <li key={pull.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 wrap-anywhere px-3 py-2">
                <Link href={pullsUrl(repo, pull.id)} className="font-medium">#{pull.id} {pull.title}</Link>
                <PullStatusBadge status={pull.status} />
                <span className="text-xs text-muted">Into <code>{pull.targetBranch}</code></span>
              </li>
            ))}
          </ul>
        )}
      </Collapsible>
      <Collapsible title="Reports">
        {task.reports.length === 0 ? <Empty>No reports.</Empty> : (
          <ul className="divide-y divide-line text-sm">
            {task.reports.map((report) => (
              <li key={report.pageId} className="flex flex-wrap items-center gap-x-3 gap-y-1 wrap-anywhere px-3 py-2">
                <Link href={docsUrl(repo, report.pageId)} className="font-medium">{report.title}</Link>
                <Badge>Version {report.version}</Badge>
                <time className="text-xs text-muted" dateTime={report.updatedAt} title={fullDate(report.updatedAt)}>
                  {timeAgo(report.updatedAt)}
                </time>
              </li>
            ))}
          </ul>
        )}
      </Collapsible>
      </div>
    </div>
  )
}

export default function TaskPage() {
  const { key: repo } = useRepoCtx()
  const { taskRef = '' } = useParams<{ taskRef: string }>()
  const validRef = isTaskRef(taskRef)
  const task = useQuery({
    queryKey: ['tasks', repo, 'detail', taskRef],
    queryFn: () => api.task(repo, taskRef),
    enabled: validRef,
  })

  return (
    <div>
      {!validRef || (task.error instanceof ApiError && task.error.status === 404) ? (
        <div className="panel"><Empty>Task not found.</Empty></div>
      ) : task.isPending ? <Spinner /> : task.isError ? (
        <ErrorBox error={task.error} />
      ) : <TaskContent repo={repo} task={task.data} />}
    </div>
  )
}
