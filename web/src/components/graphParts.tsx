'use client'

import { useState } from 'react'
import type { ReactNode } from 'react'
import Link from 'next/link'
import { useQuery } from '@tanstack/react-query'
import { api } from '../lib/api'
import type { GraphBuilding, GraphConfidence, GraphCoverage, GraphEdge, GraphFile, GraphImpactHit } from '../lib/api'
import { blobUrl } from '../lib/refs'
import { Badge, Box, ErrorBox } from './ui'

export function isBuilding(data: unknown): data is GraphBuilding {
  const status = (data as { status?: string } | undefined)?.status
  return status === 'building' || status === 'pending_index'
}

/** Polls while the server is still building the graph of the commit. */
export const graphPoll = (query: { state: { data: unknown } }) => (isBuilding(query.state.data) ? 3000 : false)

export function BuildingNotice({ state }: { state: GraphBuilding }) {
  return (
    <p className="p-3 text-xs text-muted" role="status">
      {state.status === 'pending_index'
        ? 'The dependency graph will be built once indexing of this commit finishes. Checking again shortly…'
        : 'The dependency graph is being built. Checking again shortly…'}
    </p>
  )
}

export function coverageText(c: GraphCoverage): string {
  const parts = [`${c.analyzed} of ${c.files} files analyzed`]
  if (c.pending) parts.push(`${c.pending} pending`)
  if (c.unsupported) parts.push(`${c.unsupported} unsupported`)
  if (c.skipped) parts.push(`${c.skipped} skipped`)
  if (c.truncated) parts.push(`${c.truncated} truncated`)
  if (c.languages.length) parts.push(c.languages.join(', '))
  return parts.join(' · ')
}

export function CoverageLine({ coverage, className = '' }: { coverage: GraphCoverage; className?: string }) {
  return (
    <p className={`text-xs text-muted ${className}`}>
      {coverage.graph === 'partial' && <Badge tone="warn">partial</Badge>} {coverageText(coverage)}
      {coverage.graph === 'partial' && ' · results may be incomplete until indexing finishes'}
    </p>
  )
}

const confidenceTone = { exact: 'good', resolved: 'accent', candidate: 'warn' } as const

export function ConfidenceBadge({ confidence }: { confidence: GraphConfidence }) {
  return confidence === 'candidate' ? (
    <span title="Name-based guess, not a confirmed dependency">
      <Badge tone="warn">guess</Badge>
    </span>
  ) : (
    <Badge tone={confidenceTone[confidence]}>{confidence}</Badge>
  )
}

export function GuessToggle({ on, onChange }: { on: boolean; onChange: (v: boolean) => void }) {
  return (
    <label className="flex cursor-pointer items-center gap-1.5 text-xs text-muted">
      <input type="checkbox" checked={on} onChange={(e) => onChange(e.target.checked)} />
      Show guesses
    </label>
  )
}

export function FileLink({ repo, refName, path, line }: { repo: string; refName: string; path: string; line?: number }) {
  return (
    <Link href={`${blobUrl(repo, refName, path)}${line ? `#L${line}` : ''}`} className="min-w-0 break-all font-mono text-xs">
      {path}
      {line ? `:${line}` : ''}
    </Link>
  )
}

export function SectionTitle({ children }: { children: ReactNode }) {
  return <h3 className="mb-1 mt-3 text-[11px] font-semibold uppercase tracking-wide text-muted first:mt-0">{children}</h3>
}

export interface SymbolTarget {
  path: string
  name: string
}

/** Small panel with the references of one symbol (/graph/symbol). */
export function SymbolRefsPanel({
  repo,
  refName,
  target,
  showGuesses,
  onClose,
}: {
  repo: string
  refName: string
  target: SymbolTarget
  showGuesses: boolean
  onClose: () => void
}) {
  const q = useQuery({
    queryKey: ['graph-symbol', repo, refName, target.path, target.name, showGuesses],
    queryFn: () => api.graphSymbol(repo, refName, target.path, target.name, showGuesses),
    retry: false,
    staleTime: 60_000,
    refetchInterval: graphPoll,
  })
  const data = q.data
  return (
    <section className="border-t border-line bg-subtle p-3 text-xs" aria-label="Symbol references">
      <div className="mb-1 flex items-start justify-between gap-2">
        <div className="min-w-0 break-all">
          <span className="font-semibold">References to </span>
          <span className="font-mono">{target.name}</span>
          <div className="text-muted">{target.path}</div>
        </div>
        <button type="button" className="shrink-0 text-muted hover:text-fg" onClick={onClose} aria-label="Close references">
          ✕
        </button>
      </div>
      {q.isPending && <p className="text-muted">Loading…</p>}
      {q.isError && <ErrorBox error={q.error} />}
      {data && isBuilding(data) && <BuildingNotice state={data} />}
      {data && !isBuilding(data) && (
        <>
          {data.coverage.graph === 'partial' && <CoverageLine coverage={data.coverage} className="mb-1" />}
          {data.references.length === 0 ? (
            <p className="text-muted">No references found{showGuesses ? '' : ' (guesses hidden)'}.</p>
          ) : (
            <ul className="max-h-48 space-y-1 overflow-y-auto">
              {data.references.map((r, i) => (
                <EdgeRow key={`${r.path}:${r.line}:${i}`} repo={repo} refName={refName} edge={r} />
              ))}
            </ul>
          )}
          {data.ambiguous.count > 0 && (
            <p className="mt-1 text-muted">{data.ambiguous.count} more name-only usages could not be attributed to one definition.</p>
          )}
          {data.truncated.references && (
            <p className="mt-1 text-muted">Showing {data.truncated.references.shown} of {data.truncated.references.total}.</p>
          )}
        </>
      )}
    </section>
  )
}

/**
 * One edge. `uses`: this file -> edge.path (edge.symbol is defined in edge.path);
 * `usedBy`: edge.path -> this file (edge.toSymbol is defined in `selfPath`); `refs`: plain reference list.
 */
export function EdgeRow({
  repo,
  refName,
  edge,
  mode = 'refs',
  selfPath,
  onSymbol,
}: {
  repo: string
  refName: string
  edge: GraphEdge
  mode?: 'refs' | 'uses' | 'usedBy'
  selfPath?: string
  onSymbol?: (target: SymbolTarget) => void
}) {
  const guess = edge.confidence === 'candidate'
  const link = (path: string, name: string) =>
    onSymbol ? (
      <button type="button" className="font-mono text-accent hover:underline" onClick={() => onSymbol({ path, name })} title="Show references">
        {name}
      </button>
    ) : (
      <span className="font-mono">{name}</span>
    )
  return (
    <li className={`flex flex-wrap items-baseline gap-x-2 gap-y-0.5 ${guess ? 'italic opacity-80' : ''}`}>
      <FileLink repo={repo} refName={refName} path={edge.path} line={mode === 'uses' ? undefined : edge.line} />
      {mode === 'uses' && edge.symbol && <span className="text-[11px]">{link(edge.path, edge.symbol)}</span>}
      {mode !== 'uses' && edge.symbol && <span className="font-mono text-[11px] text-muted">{edge.symbol}</span>}
      {mode === 'usedBy' && edge.toSymbol && selfPath && (
        <span className="text-[11px] text-muted">→ {link(selfPath, edge.toSymbol)}</span>
      )}
      <span className="text-[11px] text-muted">
        {edge.kind}
        {mode === 'uses' ? ` · line ${edge.line}` : ''}
      </span>
      <ConfidenceBadge confidence={edge.confidence} />
    </li>
  )
}

const notAnalyzedReasons: Record<string, string> = {
  pending: 'it has not been indexed yet',
  unsupported: 'its language is not supported by the dependency graph',
  skipped: 'it is binary or too large',
  binary: 'it is binary',
  too_large: 'it is too large',
}

function Truncated({ data, list }: { data: GraphFile; list: string }) {
  const t = data.truncated[list]
  return t ? <p className="mt-1 text-muted">Showing {t.shown} of {t.total}.</p> : null
}

function importDetail(repo: string, refName: string, imp: GraphFile['imports'][number]): ReactNode {
  switch (imp.status) {
    case 'exact':
      return (
        <span className="flex flex-col">
          {(imp.paths ?? []).map((p) => (
            <FileLink key={p} repo={repo} refName={refName} path={p} />
          ))}
        </span>
      )
    case 'namespace':
      return <span className="text-muted">namespace {imp.namespace}</span>
    case 'external':
      return <span className="text-muted">external</span>
    default:
      return <span className="text-warn">unresolved</span>
  }
}

function LineLink({ repo, refName, path, line }: { repo: string; refName: string; path: string; line: number }) {
  return (
    <Link
      href={`${blobUrl(repo, refName, path)}#L${line}`}
      className="font-mono text-[11px]"
      onClick={() => document.getElementById(`L${line}`)?.scrollIntoView({ block: 'center' })}
    >
      L{line}
    </Link>
  )
}

/** "Dependencies" side panel of the file view (/graph/file). */
export function DependenciesPanel({
  repo,
  path,
  refName,
  showGuesses,
  onShowGuesses,
  onSymbol,
}: {
  repo: string
  path: string
  refName: string
  showGuesses: boolean
  onShowGuesses: (v: boolean) => void
  onSymbol: (target: SymbolTarget) => void
}) {
  const q = useQuery({
    queryKey: ['graph-file', repo, refName, path, showGuesses],
    queryFn: () => api.graphFile(repo, refName, path, showGuesses),
    retry: false,
    staleTime: 60_000,
    refetchInterval: graphPoll,
  })
  if (q.isPending) return <p className="p-3 text-xs text-muted">Loading dependencies…</p>
  if (q.isError) return <p className="p-3 text-xs text-muted">Dependencies are not available.</p>
  const d = q.data
  if (isBuilding(d)) return <BuildingNotice state={d} />
  const usedBy = d.usedBy.filter((e) => showGuesses || e.confidence !== 'candidate')
  const uses = d.uses.filter((e) => showGuesses || e.confidence !== 'candidate')
  return (
    <div className="max-h-[70vh] overflow-y-auto p-3 text-xs">
      <div className="mb-2 flex items-center justify-between gap-2">
        <GuessToggle on={showGuesses} onChange={onShowGuesses} />
      </div>
      <CoverageLine coverage={d.coverage} className="mb-2" />
      {!d.analyzed ? (
        <p className="rounded-md border border-line bg-subtle p-2" role="status">
          This file is not analyzed{d.reason ? `: ${notAnalyzedReasons[d.reason] ?? d.reason}` : ''}. Its own imports are
          unknown; the list below only shows files that reference it.
        </p>
      ) : (
        <>
          <SectionTitle>Imports ({d.imports.length})</SectionTitle>
          {d.imports.length === 0 ? (
            <p className="text-muted">This file imports nothing.</p>
          ) : (
            <ul className="space-y-1">
              {d.imports.map((imp, i) => (
                <li key={`${imp.line}:${imp.spec}:${i}`} className="flex flex-wrap items-baseline gap-x-2">
                  <span className="break-all font-mono">{imp.spec}</span>
                  <LineLink repo={repo} refName={refName} path={path} line={imp.line} />
                  {importDetail(repo, refName, imp)}
                </li>
              ))}
            </ul>
          )}
          <Truncated data={d} list="imports" />
          {uses.length > 0 && (
            <>
              <SectionTitle>Uses ({uses.length})</SectionTitle>
              <ul className="space-y-1">
                {uses.map((e, i) => (
                  <EdgeRow key={`${e.path}:${e.line}:${i}`} repo={repo} refName={refName} edge={e} mode="uses" onSymbol={onSymbol} />
                ))}
              </ul>
              <Truncated data={d} list="uses" />
            </>
          )}
        </>
      )}
      <SectionTitle>Used by ({usedBy.length})</SectionTitle>
      {usedBy.length === 0 ? (
        <p className="text-muted">
          {d.analyzed
            ? `No other analyzed file uses this one${showGuesses ? '' : ' (guesses hidden)'}.`
            : 'No analyzed file references this one.'}
        </p>
      ) : (
        <ul className="space-y-1">
          {usedBy.map((e, i) => (
            <EdgeRow key={`${e.path}:${e.line}:${i}`} repo={repo} refName={refName} edge={e} mode="usedBy" selfPath={path} onSymbol={onSymbol} />
          ))}
        </ul>
      )}
      <Truncated data={d} list="usedBy" />
      {d.analyzed && d.ambiguous.length > 0 && (
        <>
          <SectionTitle>Ambiguous ({d.ambiguous.length})</SectionTitle>
          <p className="text-muted">Names with several possible definitions; not attributed to any file.</p>
          <ul className="mt-1 space-y-0.5">
            {d.ambiguous.map((a, i) => (
              <li key={`${a.line}:${a.name}:${i}`} className="flex gap-2">
                <span className="font-mono">{a.name}</span>
                <LineLink repo={repo} refName={refName} path={path} line={a.line} />
                <span className="text-muted">{a.definitions} definitions</span>
              </li>
            ))}
          </ul>
        </>
      )}
      {d.analyzed && d.dynamic.length > 0 && (
        <>
          <SectionTitle>Dynamic ({d.dynamic.length})</SectionTitle>
          <p className="text-muted">Computed imports or calls the analysis cannot follow.</p>
          <ul className="mt-1 space-y-0.5">
            {d.dynamic.map((x, i) => (
              <li key={`${x.line}:${i}`} className="flex gap-2">
                <LineLink repo={repo} refName={refName} path={path} line={x.line} />
                <span className="text-muted">{x.reason}</span>
              </li>
            ))}
          </ul>
        </>
      )}
      {d.factsTruncated && <p className="mt-2 text-muted">This file is large; its analysis was cut short.</p>}
    </div>
  )
}

function hitLabel(h: GraphImpactHit): string {
  return h.symbol ? `${h.path}#${h.symbol}` : h.path
}

function ImpactRow({ repo, refName, hit }: { repo: string; refName: string; hit: GraphImpactHit }) {
  return (
    <li className={`px-3 py-1.5 ${hit.confidence === 'candidate' ? 'italic opacity-80' : ''}`}>
      <div className="flex flex-wrap items-baseline gap-x-2">
        <FileLink repo={repo} refName={refName} path={hit.path} />
        {hit.symbol && <span className="font-mono text-xs text-muted">{hit.symbol}</span>}
        <ConfidenceBadge confidence={hit.confidence} />
      </div>
      {hit.via.length > 0 && (
        <div className="break-all font-mono text-[11px] text-muted">via {hit.via.join(' → ')}</div>
      )}
    </li>
  )
}

function ImpactGroups({ repo, refName, hits }: { repo: string; refName: string; hits: GraphImpactHit[] }) {
  const distances = [...new Set(hits.map((h) => h.distance))].sort((a, b) => a - b)
  return (
    <>
      {distances.map((dist) => (
        <div key={dist}>
          <h4 className="border-b border-line bg-subtle px-3 py-1 text-xs font-semibold text-muted">
            {dist === 1 ? 'Directly affected' : `Distance ${dist}`}
          </h4>
          <ul className="divide-y divide-line">
            {hits
              .filter((h) => h.distance === dist)
              .map((h, i) => (
                <ImpactRow key={`${hitLabel(h)}:${i}`} repo={repo} refName={refName} hit={h} />
              ))}
          </ul>
        </div>
      ))}
    </>
  )
}

/** Impact of a pull request (/graph/impact?base&head). */
export function ImpactPanel({ repo, base, head, refName }: { repo: string; base: string; head: string; refName: string }) {
  const [showGuesses, setShowGuesses] = useState(false)
  const q = useQuery({
    queryKey: ['graph-impact', repo, base, head, showGuesses],
    queryFn: () => api.graphImpact(repo, base, head, showGuesses),
    retry: false,
    staleTime: 60_000,
    refetchInterval: graphPoll,
  })
  const d = q.data
  let body: ReactNode = null
  if (q.isPending) body = <p className="p-3 text-sm text-muted">Loading impact…</p>
  else if (q.isError) body = <ErrorBox error={q.error} />
  else if (isBuilding(d)) body = <BuildingNotice state={d} />
  else if (d) {
    const guesses = d.candidates ?? []
    const trunc = (list: string) =>
      d.truncated[list] ? (
        <p className="px-3 py-1.5 text-xs text-muted">Showing {d.truncated[list].shown} of {d.truncated[list].total}.</p>
      ) : null
    body = (
      <div className="text-sm">
        <div className="border-b border-line px-3 py-2">
          <CoverageLine coverage={d.coverage} />
        </div>
        {d.notAnalyzed.length > 0 && (
          <div className="border-b border-line bg-subtle px-3 py-2 text-xs" role="status">
            <p className="font-medium">Not analyzed, so their impact is unknown ({d.notAnalyzed.length})</p>
            <ul className="mt-1 space-y-0.5">
              {d.notAnalyzed.map((p) => (
                <li key={p}><FileLink repo={repo} refName={refName} path={p} /></li>
              ))}
            </ul>
          </div>
        )}
        <h3 className="border-b border-line px-3 py-1.5 text-xs font-semibold uppercase tracking-wide text-muted">
          Changed ({d.changed.length})
        </h3>
        {d.changed.length === 0 ? (
          <p className="px-3 py-2 text-muted">No changed files.</p>
        ) : (
          <ul className="divide-y divide-line">
            {d.changed.map((c) => (
              <li key={c.path} className="px-3 py-1.5">
                <div className="flex flex-wrap items-baseline gap-x-2">
                  <FileLink repo={repo} refName={refName} path={c.path} />
                  <Badge tone={c.status === 'deleted' ? 'bad' : c.status === 'added' ? 'good' : 'neutral'}>{c.status}</Badge>
                </div>
                {c.symbols.length === 0 && c.removedSymbols.length === 0 ? (
                  <div className="text-xs text-muted">No symbol changed; treated as a file-level change.</div>
                ) : (
                  <div className="flex flex-wrap gap-x-3 text-xs">
                    {c.symbols.map((sym) => (
                      <span key={`${sym.name}:${sym.line}`} className="font-mono">
                        <span className="text-muted">{sym.kind} </span>{sym.name}
                      </span>
                    ))}
                    {c.removedSymbols.map((name) => (
                      <span key={`-${name}`} className="font-mono text-bad">
                        <span className="text-muted">removed </span>{name}
                      </span>
                    ))}
                  </div>
                )}
              </li>
            ))}
          </ul>
        )}
        {trunc('changed')}
        <h3 className="border-y border-line px-3 py-1.5 text-xs font-semibold uppercase tracking-wide text-muted">
          Affected files ({d.impacted.length}, depth {d.depth})
        </h3>
        {d.impacted.length === 0 ? (
          <p className="px-3 py-2 text-muted">
            No other analyzed file depends on the changed code{d.notAnalyzed.length > 0 ? ', but some changed files were not analyzed' : ''}
            {d.coverage.graph === 'partial' ? ' (the graph is partial)' : ''}.
          </p>
        ) : (
          <ImpactGroups repo={repo} refName={refName} hits={d.impacted} />
        )}
        {trunc('impacted')}
        {showGuesses && (
          <>
            <h3 className="border-y border-line px-3 py-1.5 text-xs font-semibold uppercase tracking-wide text-muted">
              Guesses ({guesses.length}) <span className="font-normal normal-case">name-based, not confirmed</span>
            </h3>
            {guesses.length === 0 ? (
              <p className="px-3 py-2 text-muted">No additional guesses.</p>
            ) : (
              <ImpactGroups repo={repo} refName={refName} hits={guesses} />
            )}
            {trunc('candidates')}
          </>
        )}
        {d.dynamic.length > 0 && (
          <>
            <h3 className="border-y border-line px-3 py-1.5 text-xs font-semibold uppercase tracking-wide text-muted">
              Dynamic usages ({d.dynamic.length}) <span className="font-normal normal-case">cannot be followed</span>
            </h3>
            <ul className="space-y-0.5 px-3 py-2 text-xs">
              {d.dynamic.map((x, i) => (
                <li key={`${x.path}:${x.line}:${i}`} className="flex flex-wrap gap-x-2">
                  <FileLink repo={repo} refName={refName} path={x.path} line={x.line} />
                  <span className="text-muted">{x.reason}</span>
                </li>
              ))}
            </ul>
          </>
        )}
      </div>
    )
  }
  return (
    <Box title="Impact" right={<GuessToggle on={showGuesses} onChange={setShowGuesses} />}>
      {body}
    </Box>
  )
}
