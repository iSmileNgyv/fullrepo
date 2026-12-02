import { Link, useParams } from 'react-router-dom'
import { useQuery } from '@tanstack/react-query'
import { FolderOpen } from 'lucide-react'
import { api } from '../lib/api'
import { authorLabel, bodyLines, firstLine, fullDate, shortId, timeAgo } from '../lib/format'
import { commitUrl, treeUrl } from '../lib/refs'
import { DiffView } from '../components/DiffView'
import { useRepoCtx } from '../components/RepoLayout'
import { Avatar, Box, btn, CopyButton, ErrorBox, Spinner } from '../components/ui'

export default function CommitPage() {
  const { key } = useRepoCtx()
  const { id = '' } = useParams()
  const commit = useQuery({ queryKey: ['commit', key, id], queryFn: () => api.commit(key, id) })
  const diff = useQuery({ queryKey: ['commitdiff', key, id], queryFn: () => api.commitDiff(key, id) })
  const c = commit.data

  return (
    <div>
      {commit.isPending ? (
        <Spinner />
      ) : commit.isError ? (
        <ErrorBox error={commit.error} />
      ) : (
        <Box className="mb-4">
          <div className="p-4">
            <h1 className="mb-1 text-lg font-semibold">{firstLine(c?.message)}</h1>
            {bodyLines(c?.message) && <pre className="mb-2 whitespace-pre-wrap font-sans text-sm text-muted">{bodyLines(c?.message)}</pre>}
            <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
              <span className="flex items-center gap-2">
                <Avatar name={c ? authorLabel(c) : 'unknown'} />
                <strong>{c ? authorLabel(c) : 'unknown'}</strong>
                <span className="text-muted" title={fullDate(c?.timestamp)}>
                  committed {timeAgo(c?.timestamp)}
                </span>
              </span>
              <span className="flex flex-wrap items-center gap-3 text-xs text-muted">
                {c?.parent && (
                  <span>
                    parent <Link to={commitUrl(key, c.parent)} className="font-mono">{shortId(c.parent)}</Link>
                  </span>
                )}
                {c?.mergeParent && (
                  <span>
                    merge parent <Link to={commitUrl(key, c.mergeParent)} className="font-mono">{shortId(c.mergeParent)}</Link>
                  </span>
                )}
                <span className="flex items-center gap-1">
                  commit <span className="font-mono text-fg">{shortId(id)}</span>
                  <CopyButton text={id} label="Copy commit id" />
                </span>
                {c?.branch && <span>on {c.branch}</span>}
              </span>
              <span className="flex-1" />
              <Link to={treeUrl(key, id)} className={`${btn} hover:no-underline`}>
                <FolderOpen className="h-4 w-4" aria-hidden />
                Browse files
              </Link>
            </div>
          </div>
        </Box>
      )}
      {diff.isPending ? <Spinner label="Loading diff" /> : diff.isError ? <ErrorBox error={diff.error} /> : <DiffView diff={diff.data} />}
    </div>
  )
}
