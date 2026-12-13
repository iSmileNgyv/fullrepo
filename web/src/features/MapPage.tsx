'use client'

import Link from 'next/link'
import { useQueryParams } from '../lib/queryParams'
import { useQuery } from '@tanstack/react-query'
import { api } from '../lib/api'
import { treeUrl } from '../lib/refs'
import { BuildingNotice, CoverageLine, FileLink, graphPoll, isBuilding } from '../components/graphParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Box, ErrorBox, Spinner, PageHeader } from '../components/ui'

const th = 'px-3 py-1.5 text-left text-xs font-semibold text-muted'
const td = 'px-3 py-1.5 align-top'

export default function MapPage() {
  const { key, info, refs } = useRepoCtx()
  const [params, setParams] = useQueryParams()
  const ref = params.get('ref') || info.defaultBranch
  const path = (params.get('path') ?? '').replace(/^\/+|\/+$/g, '')
  const parsed = Number(params.get('depth'))
  const depth = Number.isInteger(parsed) && parsed >= 1 && parsed <= 4 ? parsed : 2

  const update = (next: Record<string, string | null>) => {
    const p = new URLSearchParams(params)
    for (const [k, v] of Object.entries(next)) {
      if (v === null || v === '') p.delete(k)
      else p.set(k, v)
    }
    setParams(p)
  }
  const q = useQuery({
    queryKey: ['graph-map', key, ref, path, depth],
    queryFn: () => api.graphMap(key, ref, path, depth),
    retry: false,
    staleTime: 60_000,
    refetchInterval: graphPoll,
  })

  const segments = path ? path.split('/') : []
  const label = (p: string) => (p === '' ? '(root)' : p)
  const d = q.data
  const baseDepth = segments.length

  return (
    <div className="space-y-4">
      <PageHeader title="Map" subtitle="How the code is laid out and what depends on what" />
      <div className="flex flex-wrap items-center gap-3">
        <RefSelector refs={refs} current={ref} onSelect={(r) => update({ ref: r === info.defaultBranch ? null : r })} />
        <nav className="flex flex-wrap items-center gap-1 text-sm" aria-label="Map path">
          <button type="button" className="text-accent hover:underline" onClick={() => update({ path: null })}>
            {info.name}
          </button>
          {segments.map((seg, i) => (
            <span key={i} className="flex items-center gap-1">
              <span className="text-muted">/</span>
              <button type="button" className="text-accent hover:underline" onClick={() => update({ path: segments.slice(0, i + 1).join('/') })}>
                {seg}
              </button>
            </span>
          ))}
        </nav>
        <div className="flex items-center gap-1 text-sm" role="group" aria-label="Depth">
          <span className="text-muted">Depth</span>
          {[1, 2, 3, 4].map((n) => (
            <button
              key={n}
              type="button"
              aria-pressed={depth === n}
              onClick={() => update({ depth: n === 2 ? null : String(n) })}
              className={`rounded-md border px-2 py-0.5 text-xs ${depth === n ? 'border-accent font-semibold text-fg' : 'border-line text-muted hover:bg-inset'}`}
            >
              {n}
            </button>
          ))}
        </div>
      </div>

      {q.isPending && <Spinner />}
      {q.isError && <ErrorBox error={q.error} />}
      {d && isBuilding(d) && (
        <Box title="Dependency graph">
          <BuildingNotice state={d} />
        </Box>
      )}
      {d && !isBuilding(d) && (
        <>
          <Box title="Dependency graph" right={<span className="font-mono text-xs text-muted">{d.commit.slice(0, 8)}</span>}>
            <div className="px-3 py-2">
              <CoverageLine coverage={d.coverage} />
            </div>
          </Box>

          <Box title={`Directories (${d.dirs.length})`}>
            {d.dirs.length === 0 ? (
              <p className="p-3 text-sm text-muted">No analyzed files under {label(path)}.</p>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-sm">
                  <thead className="border-b border-line bg-subtle">
                    <tr>
                      <th className={th}>Directory</th>
                      <th className={th}>Files</th>
                      <th className={th}>Languages</th>
                      <th className={th}>Symbols</th>
                      <th className={th}>Exported</th>
                      <th className={th}>Entry points</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-line">
                    {d.dirs.map((dir) => {
                      const level = dir.path ? dir.path.split('/').length - baseDepth : 0
                      return (
                        <tr key={dir.path}>
                          <td className={td} style={{ paddingLeft: `${12 + Math.max(level - 1, 0) * 16}px` }}>
                            <button type="button" className="break-all text-left font-mono text-xs text-accent hover:underline" onClick={() => update({ path: dir.path })} title="Drill down">
                              {dir.path === path ? label(dir.path) : dir.path.split('/').pop()}
                            </button>
                            <Link className="ml-2 text-[11px] text-muted" href={treeUrl(key, ref, dir.path)}>browse</Link>
                          </td>
                          <td className={td}>
                            {dir.files}
                            {dir.unanalyzed > 0 && <span className="text-xs text-warn"> ({dir.unanalyzed} unanalyzed)</span>}
                          </td>
                          <td className={`${td} text-xs`}>
                            {Object.entries(dir.languages).map(([lang, n]) => `${lang} ${n}`).join(', ') || <span className="text-muted">none</span>}
                          </td>
                          <td className={td}>{dir.symbols}</td>
                          <td className={`${td} break-all font-mono text-xs`}>{dir.exported.join(', ')}</td>
                          <td className={td}>
                            <ul className="space-y-0.5">
                              {dir.entryPoints.map((p) => (
                                <li key={p}>
                                  <FileLink repo={key} refName={ref} path={p} />
                                </li>
                              ))}
                            </ul>
                          </td>
                        </tr>
                      )
                    })}
                  </tbody>
                </table>
              </div>
            )}
            {d.truncated.dirs && (
              <p className="border-t border-line px-3 py-2 text-xs text-muted">Showing {d.truncated.dirs.shown} of {d.truncated.dirs.total} directories. Drill down to see more.</p>
            )}
          </Box>

          <Box title={`Directory dependencies (${d.dirDeps.length})`}>
            {d.dirDeps.length === 0 ? (
              <p className="p-3 text-sm text-muted">No dependencies between directories at this depth. Only exact and resolved edges are counted.</p>
            ) : (
              <div className="overflow-x-auto">
                <table className="w-full text-sm">
                  <thead className="border-b border-line bg-subtle">
                    <tr>
                      <th className={th}>From</th>
                      <th className={th}>To</th>
                      <th className={th}>Edges</th>
                    </tr>
                  </thead>
                  <tbody className="divide-y divide-line">
                    {d.dirDeps.map((dep) => (
                      <tr key={`${dep.from}>${dep.to}`}>
                        <td className={td}>
                          <DirLink path={dep.from} label={label(dep.from)} onGo={(p) => update({ path: p })} />
                        </td>
                        <td className={td}>
                          <DirLink path={dep.to} label={label(dep.to)} onGo={(p) => update({ path: p })} />
                        </td>
                        <td className={td}>{dep.edges}</td>
                      </tr>
                    ))}
                  </tbody>
                </table>
              </div>
            )}
            {d.truncated.dirDeps && (
              <p className="border-t border-line px-3 py-2 text-xs text-muted">Showing {d.truncated.dirDeps.shown} of {d.truncated.dirDeps.total}.</p>
            )}
          </Box>
        </>
      )}
      <p className="text-xs text-muted">
        Counts are edges between files of different directories. Guesses are never included.
      </p>
    </div>
  )
}

function DirLink({ path, label, onGo }: { path: string; label: string; onGo: (p: string) => void }) {
  return (
    <button type="button" className="break-all text-left font-mono text-xs text-accent hover:underline" onClick={() => onGo(path)}>
      {label}
    </button>
  )
}
