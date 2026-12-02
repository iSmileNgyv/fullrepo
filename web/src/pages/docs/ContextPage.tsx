import { lazy, Suspense } from 'react'
import { useQuery } from '@tanstack/react-query'
import { Link } from 'react-router-dom'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, Box, btn, ErrorBox, Spinner } from '../../components/ui'
import { api } from '../../lib/api'
import { timeAgo } from '../../lib/format'
import { docsUrl } from '../../lib/refs'

const Markdown = lazy(() => import('../../components/Markdown'))

export default function ContextPage() {
  const { key: repo, perms } = useRepoCtx()
  const canPush = perms?.permissions.canPush === true
  const context = useQuery({ queryKey: ['docs', repo, 'context'], queryFn: () => api.projectContext(repo) })

  return (
    <div className="space-y-4">
      <div>
        <h1 className="text-lg font-semibold">Project context</h1>
        <p className="text-sm text-muted">Short, factual notes that humans and AI agents read first.</p>
      </div>
      {context.isPending ? <Spinner /> : context.isError ? <ErrorBox error={context.error} /> : context.data.sections.map((s) => (
        <Box
          key={s.kind}
          title={(
            <span className="flex flex-wrap items-center gap-2">
              {s.pageId !== null ? <Link to={docsUrl(repo, s.pageId)}>{s.title}</Link> : s.title}
              {s.outdated && <Badge tone="warn">Outdated</Badge>}
              {s.version !== null && <span className="text-xs font-normal text-muted">v{s.version}{s.updatedAt ? ` · ${timeAgo(s.updatedAt)}` : ''}</span>}
            </span>
          )}
          right={canPush && (
            s.pageId !== null
              ? <Link to={docsUrl(repo, s.pageId, '/edit')} className={`${btn} hover:no-underline`}>Edit</Link>
              : <Link to={docsUrl(repo, 'new', `?section=context&contextKind=${s.kind}`)} className={`${btn} hover:no-underline`}>Create</Link>
          )}
        >
          <div className="overflow-x-auto p-3">
            {s.content?.trim()
              ? <Suspense fallback={<Spinner />}><Markdown text={s.content} /></Suspense>
              : <span className="text-muted">Not written yet</span>}
          </div>
        </Box>
      ))}
    </div>
  )
}
