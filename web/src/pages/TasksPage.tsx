import { useInfiniteQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import { useRepoCtx } from '../components/RepoLayout'
import { TaskFinishBadge } from '../components/taskParts'
import { Badge, Box, btn, Empty, ErrorBox, Spinner } from '../components/ui'
import { api } from '../lib/api'
import type { TaskCursor } from '../lib/api'
import { fullDate, timeAgo } from '../lib/format'
import { tasksUrl } from '../lib/refs'

export default function TasksPage() {
  const { key: repo } = useRepoCtx()
  const list = useInfiniteQuery({
    queryKey: ['tasks', repo, 'list'],
    initialPageParam: undefined as TaskCursor | undefined,
    queryFn: ({ pageParam }) => api.tasks(repo, { before: pageParam, limit: 50 }),
    getNextPageParam: (last) => last.nextBefore ?? undefined,
  })
  const tasks = list.data?.pages.flatMap((page) => page.tasks) ?? []

  return (
    <div className="space-y-4">
      <h1 className="text-lg font-semibold">Tasks</h1>
      <Box>
        {list.isPending ? <Spinner /> : list.isError && !list.data ? <ErrorBox error={list.error} /> : (
          <>
            {tasks.length === 0 ? <Empty>No tasks yet.</Empty> : (
              <ul className="divide-y divide-line">
                {tasks.map((task) => (
                  <li key={task.taskRef} className="grid items-center gap-2 p-3 text-sm md:grid-cols-[minmax(0,2fr)_minmax(0,2fr)_1fr_1fr_auto]">
                    <Link to={tasksUrl(repo, task.taskRef)} className="wrap-anywhere font-medium">{task.taskRef}</Link>
                    <code className="wrap-anywhere text-xs text-muted">{task.branch}</code>
                    <span>{task.activeTokens} / {task.tokens} active tokens</span>
                    <span className="text-muted">
                      Last activity{' '}
                      {task.lastActivityAt ? (
                        <time dateTime={task.lastActivityAt} title={fullDate(task.lastActivityAt)}>{timeAgo(task.lastActivityAt)}</time>
                      ) : '—'}
                    </span>
                    <div>{task.finishStatus ? <TaskFinishBadge status={task.finishStatus} /> : <Badge>Unfinished</Badge>}</div>
                  </li>
                ))}
              </ul>
            )}
            {list.isError && <ErrorBox error={list.error} />}
            {list.hasNextPage && (
              <div className="border-t border-line p-3 text-center">
                <button type="button" className={btn} onClick={() => void list.fetchNextPage()} disabled={list.isFetching}>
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
