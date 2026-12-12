'use client'

import Link from 'next/link'
import { usePathname, useRouter } from 'next/navigation'
import { useQuery } from '@tanstack/react-query'
import { History } from 'lucide-react'
import { api } from '../lib/api'
import type { CommitSnapshot } from '../lib/api'
import { authorLabel, firstLine, timeAgo, fullDate } from '../lib/format'
import { commitsUrl, commitUrl, repoPath, splitRef, treeUrl } from '../lib/refs'
import { Avatar, CopyButton } from './ui'
import { useRepoCtx } from './RepoLayout'
import { shortId } from '../lib/format'

// Pathname keeps the original escape sequences for both direct and client navigation.
export function useRouteTail() {
  return usePathname().split('/').slice(3).map((segment) => {
    try { return decodeURIComponent(segment) } catch { return segment }
  }).join('/')
}

/** Resolve `<ref>/<path>` from the splat (or the default branch when empty). */
export function useRefPath() {
  const rest = useRouteTail()
  const { refs, info, refsLoading } = useRepoCtx()
  if (!rest.replace(/\//g, '')) return { ref: info.defaultBranch, path: '', ready: true }
  return { ...splitRef(rest, refs), ready: !refsLoading }
}

export function Breadcrumb({
  repo,
  name,
  refName,
  path,
  isFile,
}: {
  repo: string
  name: string
  refName: string
  path: string
  isFile?: boolean
}) {
  const parts = path ? path.split('/') : []
  return (
    <nav className="flex min-w-0 flex-wrap items-center gap-1 text-base" aria-label="Path">
      <Link href={treeUrl(repo, refName)} className="font-semibold">
        {name}
      </Link>
      {parts.map((p, i) => {
        const last = i === parts.length - 1
        const sub = parts.slice(0, i + 1).join('/')
        return (
          <span key={sub} className="flex items-center gap-1">
            <span className="text-muted">/</span>
            {last && isFile ? (
              <span className="font-semibold">{p}</span>
            ) : (
              <Link href={treeUrl(repo, refName, sub)}>{p}</Link>
            )}
          </span>
        )
      })}
    </nav>
  )
}

export function CommitMeta({ c }: { c: CommitSnapshot }) {
  const author = authorLabel(c)
  return (
    <span className="flex min-w-0 items-center gap-2">
      <Avatar name={author} />
      <span className="truncate font-semibold">{author}</span>
    </span>
  )
}

/** The "latest commit" strip above file tables. */
export function LatestCommit({ repo, refName, path, showHistory = true }: { repo: string; refName: string; path: string; showHistory?: boolean }) {
  const q = useQuery({
    queryKey: ['latest', repo, refName],
    queryFn: async () => {
      try {
        const h = await api.commits(repo, refName, 1)
        if (h.commits[0]) return h.commits[0]
      } catch {
        /* ref may be a commit id or tag */
      }
      return api.commit(repo, refName)
    },
    retry: false,
  })
  const c = q.data
  return (
    <div className="latest-commit flex flex-wrap items-center gap-x-3 gap-y-1 border-b border-line bg-subtle px-3 py-2 text-sm">
      {c ? (
        <>
          <CommitMeta c={c} />
          <Link href={commitUrl(repo, c.id)} className="latest-commit-message min-w-0 flex-1 truncate text-fg" title={firstLine(c.message)}>
            {firstLine(c.message)}
          </Link>
          <span className="flex items-center gap-1 font-mono text-xs text-muted">
            {shortId(c.id)}
            <CopyButton text={c.id} label="Copy commit id" />
          </span>
          <span className="text-muted" title={fullDate(c.timestamp)}>
            {timeAgo(c.timestamp)}
          </span>
        </>
      ) : (
        <span className="flex-1 text-muted">{q.isPending ? 'Loading…' : 'No commits yet'}</span>
      )}
      {showHistory && <Link href={commitsUrl(repo, refName, path)} className="flex items-center gap-1 text-fg">
        <History className="h-4 w-4" aria-hidden />
        History
      </Link>}
    </div>
  )
}

/** Switch ref but keep the current page kind and path. */
export function useSwitchRef(kind: 'tree' | 'blob' | 'commits') {
  const { push: navigate } = useRouter()
  const { key: repo } = useRepoCtx()
  return (ref: string, path: string) => {
    const e = (s: string) => s.split('/').map(encodeURIComponent).join('/')
    // A file may not exist on the other ref; fall back to the directory view.
    const target =
      kind === 'tree' || !path
        ? treeUrl(repo, ref, kind === 'tree' ? path : '')
        : kind === 'blob'
          ? `${repoPath(repo)}/blob/${e(ref)}/${e(path)}`
          : commitsUrl(repo, ref, path)
    navigate(target)
  }
}
