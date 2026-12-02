import { Link } from 'react-router-dom'
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { FolderOpen } from 'lucide-react'
import { api } from '../lib/api'
import { dayLabel, firstLine, fullDate, shortId, timeAgo } from '../lib/format'
import { commitUrl, treeUrl } from '../lib/refs'
import { Breadcrumb, useRefPath, useSwitchRef } from '../components/codeParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Avatar, Box, btn, CopyButton, Empty, ErrorBox, Spinner } from '../components/ui'

interface Row {
  id: string
  message: string | null
  author: string
  timestamp: string | null
}

function CommitRows({ repo, rows }: { repo: string; rows: Row[] }) {
  const groups: { day: string; rows: Row[] }[] = []
  for (const r of rows) {
    const day = dayLabel(r.timestamp)
    const last = groups[groups.length - 1]
    if (last && last.day === day) last.rows.push(r)
    else groups.push({ day, rows: [r] })
  }
  return (
    <div className="space-y-4">
      {groups.map((g) => (
        <section key={g.day + g.rows[0].id}>
          <h3 className="mb-1 text-xs font-semibold text-muted">Commits on {g.day}</h3>
          <Box>
            <ul className="divide-y divide-line">
              {g.rows.map((r) => (
                <li key={r.id} className="flex flex-wrap items-center gap-x-3 gap-y-1 px-3 py-2">
                  <div className="min-w-0 flex-1">
                    <Link to={commitUrl(repo, r.id)} className="block truncate font-semibold text-fg">
                      {firstLine(r.message)}
                    </Link>
                    <div className="mt-0.5 flex items-center gap-2 text-xs text-muted">
                      <Avatar name={r.author} />
                      <span className="truncate">{r.author}</span>
                      <span title={fullDate(r.timestamp)}>committed {timeAgo(r.timestamp)}</span>
                    </div>
                  </div>
                  <div className="flex items-center gap-1">
                    <Link to={commitUrl(repo, r.id)} className="rounded border border-line px-1.5 font-mono text-xs">
                      {shortId(r.id)}
                    </Link>
                    <CopyButton text={r.id} label="Copy commit id" />
                    <Link to={treeUrl(repo, r.id)} className="rounded p-1 text-muted hover:bg-inset" title="Browse files at this commit" aria-label="Browse files at this commit">
                      <FolderOpen className="h-4 w-4" />
                    </Link>
                  </div>
                </li>
              ))}
            </ul>
          </Box>
        </section>
      ))}
    </div>
  )
}

function BranchHistory({ repo, refName }: { repo: string; refName: string }) {
  const q = useInfiniteQuery({
    queryKey: ['commits', repo, refName],
    queryFn: ({ pageParam }) => api.commits(repo, refName, 30, pageParam),
    initialPageParam: undefined as string | undefined,
    getNextPageParam: (last) => {
      if (!last.hasMore) return undefined
      return last.commits[last.commits.length - 1]?.parent ?? undefined
    },
  })
  if (q.isPending) return <Spinner />
  if (q.isError) return <ErrorBox error={q.error} />
  const rows = q.data.pages.flatMap((p) =>
    p.commits.map((c) => ({ id: c.id, message: c.message, author: c.authorUid ?? 'unknown', timestamp: c.timestamp })),
  )
  if (rows.length === 0) return <Box><Empty>No commits.</Empty></Box>
  return (
    <>
      <CommitRows repo={repo} rows={rows} />
      {q.hasNextPage && (
        <div className="mt-4 text-center">
          <button type="button" className={btn} disabled={q.isFetchingNextPage} onClick={() => void q.fetchNextPage()}>
            {q.isFetchingNextPage ? 'Loading…' : 'Load older commits'}
          </button>
        </div>
      )}
    </>
  )
}

function FileHistoryList({ repo, refName, path }: { repo: string; refName: string; path: string }) {
  const q = useQuery({ queryKey: ['history', repo, refName, path], queryFn: () => api.history(repo, path, refName, 100) })
  if (q.isPending) return <Spinner />
  if (q.isError) return <ErrorBox error={q.error} />
  const rows = q.data.commits.map((c) => ({ id: c.commitId, message: c.message, author: c.authorUid ?? 'unknown', timestamp: c.timestamp ?? c.createdAt }))
  if (rows.length === 0) return <Box><Empty>No history for this file.</Empty></Box>
  return <CommitRows repo={repo} rows={rows} />
}

export default function CommitsPage() {
  const { key, info, refs } = useRepoCtx()
  const { ref, path, ready } = useRefPath()
  const switchRef = useSwitchRef('commits')
  return (
    <div>
      <div className="mb-3 flex flex-wrap items-center gap-3">
        <RefSelector refs={refs} current={ref} onSelect={(r) => switchRef(r, path)} />
        {path ? (
          <Breadcrumb repo={key} name={info.name} refName={ref} path={path} isFile />
        ) : (
          <h1 className="text-base font-semibold">Commits</h1>
        )}
      </div>
      {!ready ? <Spinner /> : path ? <FileHistoryList repo={key} refName={ref} path={path} /> : <BranchHistory repo={key} refName={ref} />}
    </div>
  )
}
