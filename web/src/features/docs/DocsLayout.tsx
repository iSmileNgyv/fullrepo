'use client'

import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import Link from 'next/link'
import { usePathname } from 'next/navigation'
import { BookOpen, ChevronDown, ChevronRight, FilePlus, ListTree } from 'lucide-react'
import { useRepoCtx } from '../../components/RepoLayout'
import { Badge, btn, ErrorBox, Spinner } from '../../components/ui'
import { api } from '../../lib/api'
import type { DocPageSummary } from '../../lib/api'
import { docsUrl } from '../../lib/refs'
import { byOrder } from './docParts'

function TreeNode({ repo, page, children, current, depth }: {
  repo: string
  page: DocPageSummary
  children: Map<number | null, DocPageSummary[]>
  current: string
  depth: number
}) {
  const kids = children.get(page.id) ?? []
  const active = current === String(page.id)
  return (
    <li>
      <Link
        href={docsUrl(repo, page.id)}
        aria-current={active ? 'page' : undefined}
        style={{ paddingLeft: 8 + depth * 14 }}
        className={`flex items-center gap-1.5 rounded py-1 pr-2 text-sm wrap-anywhere hover:bg-inset hover:no-underline ${
          active ? 'bg-inset font-semibold text-fg' : 'text-muted'
        }`}
      >
        <span className="min-w-0">{page.title}</span>
        {page.outdated && <span title="Outdated" className="size-2 shrink-0 rounded-full bg-warn" aria-label="Outdated" />}
      </Link>
      {kids.length > 0 && (
        <ul>
          {kids.map((kid) => (
            <TreeNode key={kid.id} repo={repo} page={kid} children={children} current={current} depth={depth + 1} />
          ))}
        </ul>
      )}
    </li>
  )
}

export default function DocsLayout({ children: content }: { children: React.ReactNode }) {
  const ctx = useRepoCtx()
  const { key: repo, perms } = ctx
  const pathname = usePathname()
  const [open, setOpen] = useState(false)
  const canPush = perms?.permissions.canPush === true
  const list = useQuery({ queryKey: ['docs', repo, 'list'], queryFn: () => api.docs(repo) })
  const prefix = `${docsUrl(repo)}/`
  const current = pathname.startsWith(prefix) ? pathname.slice(prefix.length).split('/')[0] : ''

  const pages = (list.data?.pages ?? []).filter((p) => !p.archived)
  const docs = pages.filter((p) => p.section === 'docs')
  const reports = pages.filter((p) => p.section === 'reports').sort(byOrder)
  const children = new Map<number | null, DocPageSummary[]>()
  const ids = new Set(docs.map((p) => p.id))
  for (const page of [...docs].sort(byOrder)) {
    const parent = page.parentId !== null && ids.has(page.parentId) ? page.parentId : null
    children.set(parent, [...(children.get(parent) ?? []), page])
  }

  return (
    <div className="grid gap-4 md:grid-cols-[260px_minmax(0,1fr)]">
      <aside className="min-w-0">
        <button
          type="button"
          className={`${btn} mb-2 w-full justify-between md:hidden`}
          aria-expanded={open}
          onClick={() => setOpen(!open)}
        >
          <span className="flex items-center gap-1.5"><ListTree className="h-4 w-4" aria-hidden />Pages</span>
          {open ? <ChevronDown className="h-4 w-4" aria-hidden /> : <ChevronRight className="h-4 w-4" aria-hidden />}
        </button>
        <div className={`${open ? 'block' : 'hidden'} space-y-3 md:block`}>
          <div className="flex flex-wrap gap-2">
            <Link href={docsUrl(repo, 'context')} className={`${btn} hover:no-underline`}>
              <BookOpen className="h-4 w-4" aria-hidden />Project context
            </Link>
            {canPush && (
              <Link href={docsUrl(repo, 'new', '?section=docs')} className={`${btn} hover:no-underline`}>
                <FilePlus className="h-4 w-4" aria-hidden />New page
              </Link>
            )}
          </div>
          {list.isPending ? <Spinner /> : list.isError ? <ErrorBox error={list.error} /> : (
            <nav aria-label="Docs pages" className="space-y-3">
              <div>
                <div className="px-2 pb-1 text-xs font-semibold uppercase text-muted">Docs</div>
                {docs.length === 0
                  ? <p className="px-2 text-sm text-muted">No pages yet.</p>
                  : (
                    <ul>
                      {(children.get(null) ?? []).map((page) => (
                        <TreeNode key={page.id} repo={repo} page={page} children={children} current={current} depth={0} />
                      ))}
                    </ul>
                  )}
              </div>
              <div>
                <div className="flex items-center gap-2 px-2 pb-1 text-xs font-semibold uppercase text-muted">
                  Reports <Badge>{reports.length}</Badge>
                </div>
                {canPush && (
                  <Link href={`${docsUrl(repo)}/reports/new`} className={`${btn} mx-2 mb-1 hover:no-underline`}>
                    <FilePlus className="h-4 w-4" aria-hidden />New report
                  </Link>
                )}
                {reports.length === 0 ? (
                  <p className="px-2 text-sm text-muted">No reports yet.</p>
                ) : (
                  <ul>
                    {reports.map((page) => (
                      <TreeNode key={page.id} repo={repo} page={page} children={children} current={current} depth={0} />
                    ))}
                  </ul>
                )}
              </div>
            </nav>
          )}
        </div>
      </aside>
      <div className="min-w-0">{content}</div>
    </div>
  )
}
