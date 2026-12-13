'use client'

import { useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { useQueries, useQuery } from '@tanstack/react-query'
import { useVirtualizer } from '@tanstack/react-virtual'
import Link from 'next/link'
import { ChevronRight, Files, FolderTree, Search, X } from 'lucide-react'
import { api } from '../lib/api'
import type { TreeEntry } from '../lib/api'
import { blobUrl, treeUrl } from '../lib/refs'
import { FileGlyph } from './FileGlyph'
import { SplitView } from './SplitView'

/** "Go to file": the repository's path search on this ref, so files in closed folders are found too. */
function GoToFile({ repo, refName, onNavigate }: { repo: string; refName: string; onNavigate: () => void }) {
  const [value, setValue] = useState('')
  const [query, setQuery] = useState('')
  useEffect(() => {
    const timer = setTimeout(() => setQuery(value.trim()), 200)
    return () => clearTimeout(timer)
  }, [value])
  const found = useQuery({
    queryKey: ['search', repo, refName, 'path', query],
    queryFn: () => api.search(repo, { q: query, type: 'path', ref: refName, limit: 30 }),
    enabled: query.length >= 2,
    retry: false,
  })
  const items = found.data?.path?.items ?? []
  return (
    <div className="explorer-find">
      <label className="explorer-find-input">
        <Search size={13} aria-hidden />
        <input value={value} onChange={(event) => setValue(event.target.value)} placeholder="Go to file…" aria-label="Go to file"
          onKeyDown={(event) => { if (event.key === 'Escape') setValue('') }} />
        {value && <button type="button" aria-label="Clear" onClick={() => setValue('')}><X size={12} aria-hidden /></button>}
      </label>
      {query.length >= 2 && (
        <div className="explorer-find-results" role="region" aria-label="Matching files">
          {found.isPending ? <p className="explorer-message" role="status">Searching…</p>
            : found.isError ? <p className="explorer-message" role="alert">Search is not available.</p>
            : items.length === 0 ? <p className="explorer-message">No file matches “{query}”.</p>
            : items.map((item) => (
              <Link key={item.path} className="explorer-find-hit" prefetch={false} href={blobUrl(repo, refName, item.path)} title={item.path}
                onClick={() => { setValue(''); onNavigate() }}>
                <FileGlyph path={item.path} folder={false} />
                <span>{item.path.split('/').pop()}</span>
                <small>{item.path.split('/').slice(0, -1).join('/')}</small>
              </Link>
            ))}
        </div>
      )}
    </div>
  )
}

type ExplorerRow = { entry: TreeEntry; depth: number; branchStatus?: 'pending' | 'error' }

function Explorer({ repo, refName, currentPath, isFile, ready, onNavigate }: {
  repo: string
  refName: string
  currentPath: string
  isFile: boolean
  ready: boolean
  onNavigate: () => void
}) {
  const [overrides, setOverrides] = useState<Record<string, boolean>>({})
  const viewport = useRef<HTMLDivElement>(null)
  const parts = currentPath ? currentPath.split('/') : []
  const open = new Set(parts.slice(0, isFile ? -1 : parts.length).map((_, index) => parts.slice(0, index + 1).join('/')))
  for (const [path, expanded] of Object.entries(overrides)) {
    if (expanded) open.add(path)
    else open.delete(path)
  }
  const folders = ['', ...[...open].filter((path) => {
    const segments = path.split('/')
    return segments.slice(0, -1).every((_, index) => open.has(segments.slice(0, index + 1).join('/')))
  })]
  const queries = useQueries({
    queries: folders.map((path) => ({
      queryKey: ['tree', repo, refName, path],
      queryFn: () => api.tree(repo, refName, path),
      enabled: ready,
    })),
  })
  const directories = new Map(folders.map((path, index) => [path, queries[index]]))
  const rows: ExplorerRow[] = []
  const seen = new Set<string>()
  function visit(parent: string, depth: number) {
    const entries = directories.get(parent)?.data?.entries ?? []
    for (const entry of [...entries].sort((a, b) => a.type.localeCompare(b.type) || a.name.localeCompare(b.name))) {
      if (seen.has(entry.path)) continue
      seen.add(entry.path)
      const activeFolder = entry.type === 'DIR' && open.has(entry.path)
      const branch = activeFolder ? directories.get(entry.path) : undefined
      rows.push({ entry, depth, branchStatus: branch?.isError ? 'error' : branch?.isPending ? 'pending' : undefined })
      if (activeFolder) visit(entry.path, depth + 1)
    }
  }
  visit('', 0)

  const large = rows.length > 200
  const virtual = useVirtualizer({ count: rows.length, getScrollElement: () => viewport.current, estimateSize: () => 29, enabled: large, overscan: 12 })
  const items = virtual.getVirtualItems()
  const renderRow = ({ entry, depth, branchStatus }: ExplorerRow) => {
    const folder = entry.type === 'DIR'
    const expanded = folder && open.has(entry.path)
    const active = currentPath === entry.path && folder !== isFile
    return (
      <div key={entry.path} className="explorer-row" data-current={active} style={{ paddingInlineStart: 7 + depth * 13 }}>
        {folder ? (
          <button type="button" className="explorer-expand" aria-label={`${expanded ? 'Collapse' : 'Expand'} ${entry.name}`} aria-expanded={expanded}
            onClick={() => setOverrides((previous) => ({ ...previous, [entry.path]: !expanded }))}>
            <ChevronRight size={13} aria-hidden className={expanded ? 'rotate-90' : ''} />
          </button>
        ) : <span className="explorer-indent" />}
        <Link prefetch={false} href={folder ? treeUrl(repo, refName, entry.path) : blobUrl(repo, refName, entry.path)}
          aria-label={`Open ${entry.name}`} aria-current={active ? 'page' : undefined} title={entry.path} onClick={onNavigate}>
          <FileGlyph path={entry.path} folder={folder} open={expanded} />
          <span>{entry.name}</span>
        </Link>
        {branchStatus && <span className="explorer-indicator" title={branchStatus === 'error' ? 'Folder could not load' : 'Loading folder'}>{branchStatus === 'error' ? '!' : '…'}</span>}
      </div>
    )
  }

  return (
    <nav className="source-explorer" aria-label="File explorer">
      <div className="explorer-title">
        <Link href={treeUrl(repo, refName)} prefetch={false} onClick={onNavigate}>
          <FolderTree size={16} aria-hidden /> Files
        </Link>
        {ready && <span className="truncate" title={refName}>{refName}</span>}
      </div>
      {ready && <GoToFile repo={repo} refName={refName} onNavigate={onNavigate} />}
      <div className="explorer-scroll" ref={viewport}>
        {!ready || queries[0]?.isPending ? <p className="explorer-message" role="status">Loading files…</p> : queries[0]?.isError
          ? <p className="explorer-message" role="alert">Files could not load.</p>
          : rows.length === 0 && <p className="explorer-message">No files on this ref.</p>}
        {large && <div aria-hidden style={{ height: items[0]?.start ?? 0 }} />}
        {large ? items.map((item) => renderRow(rows[item.index])) : rows.map(renderRow)}
        {large && <div aria-hidden style={{ height: virtual.getTotalSize() - (items.at(-1)?.end ?? 0) }} />}
      </div>
    </nav>
  )
}

export function SourceWorkspace({ children, repo, refName, path, isFile = false, ready }: {
  children: ReactNode
  repo: string
  refName: string
  path: string
  isFile?: boolean
  ready: boolean
}) {
  const details = useRef<HTMLDetailsElement>(null)
  const explorer = <Explorer key={refName} repo={repo} refName={refName} currentPath={path} isFile={isFile} ready={ready}
    onNavigate={() => { if (details.current) details.current.open = false }} />
  return (
    <section className="source-workspace" aria-label="Source workspace">
      <SplitView label="Resize file explorer" size="235px" className="source-split" aside={explorer}
        narrowAside={<details className="source-mobile-explorer" ref={details}>
          <summary><Files size={16} aria-hidden /> File explorer <ChevronRight size={15} aria-hidden /></summary>
          {explorer}
        </details>}>
        <div className="source-document">{children}</div>
      </SplitView>
    </section>
  )
}
