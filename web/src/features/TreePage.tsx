'use client'

import { lazy, Suspense, useRef, useState } from 'react'
import { useVirtualizer } from '@tanstack/react-virtual'
import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { BookOpen, Folder, Search } from 'lucide-react'
import { api } from '../lib/api'
import type { TreeEntry } from '../lib/api'
import { baseName, firstLine, timeAgo } from '../lib/format'
import { blobUrl, treeUrl } from '../lib/refs'
import { Breadcrumb, LatestCommit, useRefPath, useSwitchRef } from '../components/codeParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { FileGlyph } from '../components/FileGlyph'
import { SourceWorkspace } from '../components/SourceWorkspace'
import { Box, CopyButton, Empty, ErrorBox, input, Skeleton, Spinner } from '../components/ui'

const Markdown = lazy(() => import('../components/Markdown'))

const MAX_LAST_COMMIT_LOOKUPS = 25

function LastCommitCell({ repo, refName, entry, enabled }: { repo: string; refName: string; entry: TreeEntry; enabled: boolean }) {
  const q = useQuery({
    queryKey: ['lastcommit', repo, refName, entry.path],
    queryFn: () => api.history(repo, entry.path, refName, 1),
    enabled: enabled && entry.type === 'FILE',
    staleTime: 5 * 60_000,
    retry: false,
  })
  const c = q.data?.commits[0]
  if (!c) return <td className="hidden sm:table-cell" colSpan={2} />
  return (
    <>
      <td className="hidden max-w-0 truncate px-3 text-muted sm:table-cell">
        <Link href={`/${encodeURIComponent(repo)}/commit/${encodeURIComponent(c.commitId)}`} className="text-muted">
          {firstLine(c.message)}
        </Link>
      </td>
      <td className="hidden whitespace-nowrap px-3 text-right text-muted sm:table-cell">{timeAgo(c.timestamp)}</td>
    </>
  )
}

export function Readme({ repo, refName, entries }: { repo: string; refName: string; entries: TreeEntry[] }) {
  const readme = entries.find((e) => e.type === 'FILE' && /^readme(\.(md|markdown))?$/i.test(e.name))
  const q = useQuery({
    queryKey: ['readme', repo, refName, readme?.path, readme?.blobHash],
    queryFn: async () => new TextDecoder().decode((await api.content(repo, readme!.path, refName)).bytes),
    enabled: !!readme,
  })
  if (!readme) return null
  const isMd = /\.(md|markdown)$/i.test(readme.name)
  return (
    <Box
      className="mt-4"
      title={
        <span className="flex items-center gap-2">
          <BookOpen className="h-4 w-4" aria-hidden />
          {readme.name}
        </span>
      }
    >
      <div className="p-4">
        {q.isPending ? (
          <Spinner />
        ) : q.isError ? (
          <ErrorBox error={q.error} />
        ) : isMd ? (
          <Suspense fallback={<Spinner />}>
            <Markdown text={q.data} />
          </Suspense>
        ) : (
          <pre className="whitespace-pre-wrap font-mono text-sm">{q.data}</pre>
        )}
      </div>
    </Box>
  )
}

/** Shown instead of the tree while the repository has no branches yet. */
export function EmptyRepo({ repo }: { repo: string }) {
  const server = window.location.origin
  const steps = [
    `fr login ${server}`,
    'cd <your-project>',
    'fr init',
    `fr remote-config --url ${server} --repo ${repo}`,
    'fr add -A',
    'fr commit -m "Initial commit"',
    'fr push',
  ].join('\n')
  return (
    <Box title="Quick setup">
      <div className="space-y-3 p-4 text-sm">
        <p className="text-muted">This repository is empty. Push an existing project from the command line:</p>
        <div className="relative">
          <pre className="overflow-x-auto rounded-md border border-line bg-subtle p-3 font-mono text-xs">{steps}</pre>
          <div className="absolute right-2 top-2">
            <CopyButton text={steps} />
          </div>
        </div>
        <p className="text-muted">
          Exclude files with a <code className="font-mono">.fullrepoignore</code> (gitignore syntax).{' '}
          <code className="font-mono">.git/</code> and <code className="font-mono">.fullrepo/</code> are never uploaded.
        </p>
      </div>
    </Box>
  )
}

function DirectoryTable({ repo, refName, path, entries }: { repo: string; refName: string; path: string; entries: TreeEntry[] }) {
  const [filter, setFilter] = useState('')
  const scroll = useRef<HTMLDivElement>(null)
  const matching = entries.map((entry, position) => ({ entry, position }))
    .filter(({ entry }) => entry.name.toLowerCase().includes(filter.trim().toLowerCase()))
  const parent = path ? 1 : 0
  const count = matching.length + parent
  const virtualized = count > 200
  const virtual = useVirtualizer({
    count,
    getScrollElement: () => scroll.current,
    estimateSize: () => 36,
    enabled: virtualized,
    overscan: 12,
  })
  const items = virtual.getVirtualItems()
  const row = (index: number) => {
    if (index === 0 && path) return (
      <tr key="parent" className="h-9 border-b border-line hover:bg-subtle" aria-rowindex={index + 1}>
        <td className="px-3" colSpan={3}>
          <Link href={treeUrl(repo, refName, path.split('/').slice(0, -1).join('/'))} className="flex items-center gap-2" aria-label="Parent directory">
            <Folder size={16} aria-hidden /> ..
          </Link>
        </td>
      </tr>
    )
    const { entry, position } = matching[index - parent]
    const directory = entry.type === 'DIR'
    return (
      <tr key={entry.path} className="h-9 border-b border-line hover:bg-subtle" aria-rowindex={index + 1}>
        <td className="w-[45%] px-3 sm:w-[35%]">
          <Link prefetch={false} href={directory ? treeUrl(repo, refName, entry.path) : blobUrl(repo, refName, entry.path)} className="flex items-center gap-2 text-fg">
            <FileGlyph path={entry.path} folder={directory} />
            <span className="truncate" title={entry.name}>{baseName(entry.name)}</span>
          </Link>
        </td>
        <LastCommitCell repo={repo} refName={refName} entry={entry} enabled={position < MAX_LAST_COMMIT_LOOKUPS} />
      </tr>
    )
  }

  return (
    <>
      <div className="flex flex-wrap items-center justify-between gap-2 border-b border-line px-3 py-2">
        <span className="text-xs font-medium text-muted">{entries.length} {entries.length === 1 ? 'entry' : 'entries'}</span>
        <label className="relative w-44">
          <Search className="pointer-events-none absolute left-2 top-2 h-4 w-4 text-muted" aria-hidden />
          <input className={`${input} pl-7`} aria-label="Filter current directory" placeholder="Filter files…" value={filter}
            onChange={(event) => { setFilter(event.target.value); scroll.current?.scrollTo({ top: 0 }) }} />
        </label>
      </div>
      {count > 0 && (
        <div ref={scroll} className={virtualized ? 'max-h-[65vh] overflow-auto' : ''} tabIndex={virtualized ? 0 : undefined} aria-label="Directory entries">
          <table className="w-full table-fixed text-sm" aria-rowcount={count}>
            <tbody>
              {virtualized && items.length > 0 && <tr aria-hidden><td colSpan={3} style={{ height: items[0].start }} /></tr>}
              {virtualized ? items.map((item) => row(item.index)) : Array.from({ length: count }, (_, index) => row(index))}
              {virtualized && <tr aria-hidden><td colSpan={3} style={{ height: virtual.getTotalSize() - (items.at(-1)?.end ?? 0) }} /></tr>}
            </tbody>
          </table>
        </div>
      )}
      {matching.length === 0 && <Empty>No entries match your filter.</Empty>}
    </>
  )
}

export default function TreePage() {
  const { key, info, refs, refsLoading } = useRepoCtx()
  const { ref, path, ready } = useRefPath()
  const switchRef = useSwitchRef('tree')
  const empty = !refsLoading && !!refs && Object.keys(refs.branches).length === 0
  const tree = useQuery({
    queryKey: ['tree', key, ref, path],
    queryFn: () => api.tree(key, ref, path),
    enabled: ready && !empty,
  })

  if (empty) return <EmptyRepo repo={key} />

  return (
    <SourceWorkspace repo={key} refName={ref} path={path} ready={ready}>
      <h1 className="sr-only">{path ? `Source directory ${path}` : `${info.name} source`}</h1>
      <div className="source-toolbar">
        <RefSelector refs={refs} current={ref} onSelect={(r) => switchRef(r, path)} />
        <Breadcrumb repo={key} name={info.name} refName={ref} path={path} />
      </div>
      <Box className="source-directory">
        <LatestCommit repo={key} refName={ref} path={path} />
        {!ready || tree.isPending ? (
          <Skeleton label="Loading directory" />
        ) : tree.isError ? (
          <ErrorBox error={tree.error} />
        ) : tree.data.entries.length === 0 ? (
          <Empty>{path ? 'This directory is empty or does not exist.' : 'This repository is empty.'}</Empty>
        ) : (
          <DirectoryTable key={`${ref}:${path}`} repo={key} refName={ref} path={path} entries={tree.data.entries} />
        )}
      </Box>
      {tree.data && <Readme repo={key} refName={ref} entries={tree.data.entries} />}
    </SourceWorkspace>
  )
}
