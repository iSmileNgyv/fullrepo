'use client'

import { useMemo, useState } from 'react'
import dynamic from 'next/dynamic'
import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { Braces, Download, History, ListTree, Lock, SquareFunction, Users } from 'lucide-react'
import { api, pathAccess, rawUrl } from '../lib/api'
import { baseName, formatBytes } from '../lib/format'
import { useFindings } from '../lib/queries'
import { blameUrl, commitsUrl, findingsUrl } from '../lib/refs'
import { SplitView } from '../components/SplitView'
import { SourceWorkspace } from '../components/SourceWorkspace'
import { FileGlyph, fileTypeLabel } from '../components/FileGlyph'
import { Breadcrumb, LatestCommit, useRefPath, useSwitchRef } from '../components/codeParts'
import { FindingSeverityBadge, FindingStatusBadge } from '../components/findingParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { DependenciesPanel, SymbolRefsPanel } from '../components/graphParts'
import type { SymbolTarget } from '../components/graphParts'
import { Box, btn, Empty, ErrorBox, Skeleton, Spinner } from '../components/ui'

const CodeView = dynamic(() => import('../components/CodeView').then((module) => module.CodeView), {
  loading: () => <Skeleton label="Loading source viewer" />,
})

function jumpToLine(line: number) {
  window.location.hash = `L${line}`
  document.getElementById(`L${line}`)?.scrollIntoView({ block: 'center' })
}

function OutlinePanel({ repo, path, refName, onSymbol }: { repo: string; path: string; refName: string; onSymbol: (t: SymbolTarget) => void }) {
  const outline = useQuery({
    queryKey: ['outline', repo, refName, path],
    queryFn: () => api.outline(repo, path, refName),
    retry: false,
    staleTime: 60_000,
  })
  if (outline.isPending) return <p className="p-3 text-xs text-muted">Loading outline…</p>
  if (outline.isError) return <p className="p-3 text-xs text-muted">Outline is not available.</p>
  const st = outline.data.status
  const reason =
    st === 'binary'
      ? 'Binary file, no outline.'
      : st === 'too_large'
        ? 'File is too large to index, no outline.'
        : st === 'error'
          ? 'File could not be read for indexing, no outline.'
          : st === 'pending'
            ? 'Not indexed yet. Try again in a moment.'
            : null
  if (reason && outline.data.symbols.length === 0) return <p className="p-3 text-xs text-muted">{reason}</p>
  if (outline.data.symbols.length === 0) {
    return (
      <p className="p-3 text-xs text-muted">
        {outline.data.indexed ? 'No symbols found in this file.' : 'Not indexed yet. Try again in a moment.'}
      </p>
    )
  }
  return (
    <ul className="max-h-[70vh] overflow-y-auto py-1 text-sm">
      {outline.data.symbols.map((s) => (
        <li key={`${s.line}:${s.name}`} className="flex items-baseline hover:bg-subtle">
          <a
            href={`#L${s.line}`}
            onClick={(e) => {
              e.preventDefault()
              jumpToLine(s.line)
            }}
            className="flex min-w-0 flex-1 items-baseline gap-2 px-3 py-0.5 text-fg hover:no-underline"
            title={`${s.kind} ${s.name}, line ${s.line}`}
          >
            <span className="shrink-0 self-center text-accent" aria-hidden>
              {s.kind === 'function' || s.kind === 'method' ? <SquareFunction size={13} /> : <Braces size={13} />}
            </span>
            <span className="sr-only">{s.kind}</span>
            <span className="min-w-0 flex-1 truncate font-mono text-xs">{s.name}</span>
            <span className="text-xs text-muted">{s.line}</span>
          </a>
          <button
            type="button"
            className="shrink-0 px-2 text-[11px] text-accent hover:underline"
            onClick={() => onSymbol({ path, name: s.name })}
            title={`Show references to ${s.name}`}
          >
            refs
          </button>
        </li>
      ))}
    </ul>
  )
}

function SidePanel({ repo, path, refName }: { repo: string; path: string; refName: string }) {
  const [tab, setTab] = useState<'outline' | 'deps'>('outline')
  const [guesses, setGuesses] = useState(false)
  const [target, setTarget] = useState<SymbolTarget | null>(null)
  return (
    <>
      <div className="flex border-b border-line text-xs" role="tablist">
        {(['outline', 'deps'] as const).map((t) => (
          <button
            key={t}
            type="button"
            role="tab"
            aria-selected={tab === t}
            onClick={() => setTab(t)}
            className={`flex-1 border-b-2 px-3 py-1.5 hover:bg-inset ${tab === t ? 'border-accent font-semibold' : 'border-transparent text-muted'}`}
          >
            {t === 'outline' ? 'Outline' : 'Dependencies'}
          </button>
        ))}
      </div>
      {tab === 'outline' ? (
        <OutlinePanel repo={repo} path={path} refName={refName} onSymbol={setTarget} />
      ) : (
        <DependenciesPanel repo={repo} path={path} refName={refName} showGuesses={guesses} onShowGuesses={setGuesses} onSymbol={setTarget} />
      )}
      {target && (
        <SymbolRefsPanel repo={repo} refName={refName} target={target} showGuesses={guesses} onClose={() => setTarget(null)} />
      )}
    </>
  )
}

const MAX_VIEW_BYTES = 2 * 1024 * 1024

function isBinary(bytes: ArrayBuffer): boolean {
  const view = new Uint8Array(bytes, 0, Math.min(bytes.byteLength, 8000))
  return view.includes(0)
}

function FileFindings({ repo, branch, path }: { repo: string; branch: string; path: string }) {
  const list = useFindings(repo, { branch, path, status: ['open', 'confirmed', 'needs_recheck'] })
  if (list.isError || !list.data) return null

  const findings = list.data.pages.flatMap((page) => page.findings)
  if (findings.length === 0) return null

  return (
    <Box title="Findings for this file" className="mb-3">
      <ul className="max-h-40 space-y-1.5 overflow-y-auto px-3 py-2 text-sm">
        {findings.map((finding) => (
          <li key={finding.id} className="flex flex-wrap items-center gap-x-2 gap-y-1">
            <FindingSeverityBadge severity={finding.severity} />
            <FindingStatusBadge status={finding.status} />
            <Link className="min-w-0 wrap-anywhere" href={findingsUrl(repo, finding.id)}>{finding.title}</Link>
          </li>
        ))}
      </ul>
      {list.hasNextPage && (
        <div className="border-t border-line px-3 py-2">
          <button type="button" className={btn} onClick={() => void list.fetchNextPage()} disabled={list.isFetching}>
            {list.isFetchingNextPage ? 'Loading…' : 'Load more findings'}
          </button>
        </div>
      )}
    </Box>
  )
}

export default function BlobPage() {
  const { key, info, refs } = useRepoCtx()
  const { ref, path, ready } = useRefPath()
  const switchRef = useSwitchRef('blob')
  const file = useQuery({
    queryKey: ['content', key, ref, path],
    queryFn: () => api.content(key, path, ref),
    enabled: ready && !!path,
  })

  // Effective protected-path rules; a failure (older server) simply shows no lock.
  const rules = useQuery({
    queryKey: ['effective-paths', key],
    queryFn: () => api.effectivePathRules(key),
    retry: false,
    staleTime: 60_000,
  })
  const [showOutline, setShowOutline] = useState(true)
  const locked = !!path && pathAccess(rules.data, path) === 'read'

  let body
  const bytes = file.data?.bytes
  const binary = !!bytes && isBinary(bytes)
  const text = useMemo(() => bytes && !binary && bytes.byteLength <= MAX_VIEW_BYTES ? new TextDecoder().decode(bytes) : null, [bytes, binary])
  if (ready && !path) body = <Empty>Choose a file from the source browser.</Empty>
  else if (!ready || file.isPending) body = <Spinner />
  else if (file.isError) body = <ErrorBox error={file.error} />
  else if (bytes && binary) body = <Empty>Binary file ({formatBytes(bytes.byteLength)}) cannot be displayed.</Empty>
  else if (bytes && bytes.byteLength > MAX_VIEW_BYTES) body = <Empty>File is too large to display ({formatBytes(bytes.byteLength)}).</Empty>
  else if (bytes && bytes.byteLength === 0) body = <Empty>This file is empty.</Empty>
  else if (text !== null) body = <CodeView key={`${ref}:${path}`} text={text} path={path} />

  const openRaw = () => {
    if (!bytes) return
    const url = URL.createObjectURL(new Blob([bytes], { type: 'text/plain;charset=utf-8' }))
    window.open(url, '_blank', 'noopener')
    setTimeout(() => URL.revokeObjectURL(url), 60_000)
  }
  const lineCount = text ? text.split('\n').length - Number(text.endsWith('\n')) : null

  return (
    <SourceWorkspace repo={key} refName={ref} path={path} isFile ready={ready}>
      <div className="source-toolbar">
        <RefSelector refs={refs} current={ref} onSelect={(r) => switchRef(r, path)} />
        <Breadcrumb repo={key} name={info.name} refName={ref} path={path} isFile />
      </div>
      {file.isSuccess && <FileFindings repo={key} branch={ref} path={path} />}
      <div className="source-editor">
        <div className="editor-tabs">
          <h1 className="editor-active-file" title={path}>
            <FileGlyph path={path} />
            <span className="truncate">{baseName(path) || 'Source'}</span>
          </h1>
          <div className="editor-tools" aria-label="File actions">
            <button type="button" onClick={() => setShowOutline((v) => !v)} aria-expanded={showOutline} disabled={!bytes || binary}>
              <ListTree size={15} aria-hidden /> Outline
            </button>
            <button type="button" onClick={openRaw} disabled={!bytes}>Raw</button>
            <a href={rawUrl(key, path, ref)} download={baseName(path)}><Download size={14} aria-hidden /> Download</a>
            <Link href={blameUrl(key, ref, path)}><Users size={14} aria-hidden /> Blame</Link>
            <Link href={commitsUrl(key, ref, path)}><History size={14} aria-hidden /> History</Link>
          </div>
        </div>
        {showOutline && bytes && !binary ? (
          <SplitView label="Resize outline and source" side="end" size="205px" className="editor-split" aside={
            <aside className="editor-inspector" aria-label="Outline and dependencies">
              <SidePanel key={path} repo={key} path={path} refName={ref} />
            </aside>
          }>
            <div className="editor-code">{body}</div>
          </SplitView>
        ) : <div className="editor-code">{body}</div>}
        <div className="editor-status">
          <span className="font-medium text-fg">{fileTypeLabel(path)}</span>
          {lineCount !== null && <span>{lineCount} lines</span>}
          {bytes && <span>{formatBytes(bytes.byteLength)}</span>}
          {locked && <span className="flex items-center gap-1 text-warn"><Lock size={13} aria-hidden /> Read-only path</span>}
        </div>
        <LatestCommit repo={key} refName={ref} path={path} showHistory={false} />
      </div>
    </SourceWorkspace>
  )
}
