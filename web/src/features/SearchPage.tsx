'use client'

import { useEffect, useState } from 'react'
import type { FormEvent, ReactNode } from 'react'
import Link from 'next/link'
import { useQueryParams } from '../lib/queryParams'
import { useInfiniteQuery, useQuery } from '@tanstack/react-query'
import { AlertTriangle, Search } from 'lucide-react'
import { ApiError, api } from '../lib/api'
import type { SearchResult, SearchType } from '../lib/api'
import { timeAgo } from '../lib/format'
import { blobUrl, commitUrl, docsUrl, findingsUrl, pullsUrl, repoPath, searchUrl, tasksUrl } from '../lib/refs'
import { FindingSeverityBadge, FindingStatusBadge } from '../components/findingParts'
import { useRepoCtx } from '../components/RepoLayout'
import { RefSelector } from '../components/RefSelector'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner, PageHeader } from '../components/ui'

function fmtBytes(n: number): string {
  if (n >= 1024 * 1024) return `${+(n / (1024 * 1024)).toFixed(1)} MiB`
  if (n >= 1024) return `${+(n / 1024).toFixed(1)} KiB`
  return `${n} bytes`
}

const SKIP_LABEL = { binary: 'binary', too_large: 'too large', error: 'unreadable' } as const

function CoverageNotice({ c, index }: { c: Ctx; index: SearchResult['index'] | undefined }) {
  const sk = index?.skipped
  const big = sk?.tooLarge ?? 0
  const bin = sk?.binary ?? 0
  const err = sk?.error ?? 0
  if (big + bin + err === 0) return null
  const parts: string[] = []
  if (big > 0) {
    const lim = index?.maxFileBytes ? ` over ${fmtBytes(index.maxFileBytes)}` : ' too large'
    parts.push(`${big} file${big === 1 ? '' : 's'}${lim}`)
  }
  if (bin > 0) parts.push(`${bin} binary file${bin === 1 ? '' : 's'}`)
  if (err > 0) parts.push(`${err} unreadable`)
  const paths = index?.skippedPaths ?? []
  return (
    <div className="rounded-md border border-line bg-subtle p-3 text-sm" role="status">
      <div className="flex items-center gap-2">
        <AlertTriangle className="h-4 w-4 shrink-0 text-muted" aria-hidden />
        Not searched by content: {parts.join(', ')}
      </div>
      {paths.length > 0 && (
        <details className="mt-2">
          <summary className="cursor-pointer text-xs text-muted">Show files</summary>
          <ul className="mt-1 space-y-0.5 text-xs">
            {paths.map((p) => (
              <li key={p.path} className="flex items-baseline gap-2">
                <Link className="wrap-anywhere font-mono" href={blobUrl(c.repo, c.ref, p.path)}>
                  {p.path}
                </Link>
                <span className="shrink-0 text-muted">{SKIP_LABEL[p.reason] ?? p.reason}</span>
              </li>
            ))}
          </ul>
        </details>
      )}
    </div>
  )
}

type Kind = Exclude<SearchType, 'all'>

const TABS: { type: SearchType; label: string }[] = [
  { type: 'all', label: 'All' },
  { type: 'code', label: 'Code' },
  { type: 'path', label: 'Files' },
  { type: 'symbol', label: 'Symbols' },
  { type: 'docs', label: 'Docs' },
  { type: 'findings', label: 'Findings' },
  { type: 'commits', label: 'Commits' },
  { type: 'pulls', label: 'Pull requests' },
  { type: 'tasks', label: 'Tasks' },
  { type: 'releases', label: 'Releases' },
]
const KINDS: Kind[] = ['code', 'path', 'symbol', 'docs', 'findings', 'commits', 'pulls', 'tasks', 'releases']
const PAGE = 20

function parseType(v: string | null): SearchType {
  return TABS.some((t) => t.type === v) ? (v as SearchType) : 'all'
}

/** Highlights matches of the query in a line; regex errors fall back to plain text. */
function Highlight({ text, q, regex, matchCase }: { text: string; q: string; regex: boolean; matchCase: boolean }) {
  const re = ((): RegExp | null => {
    try {
      const source = regex ? q : q.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')
      return new RegExp(source, matchCase ? 'g' : 'gi')
    } catch {
      return null
    }
  })()
  if (!re || !q) return <>{text}</>
  const parts: ReactNode[] = []
  let last = 0
  let guard = 0
  for (let m = re.exec(text); m && guard < 50; m = re.exec(text), guard++) {
    if (m[0] === '') {
      re.lastIndex++
      continue
    }
    if (m.index > last) parts.push(text.slice(last, m.index))
    parts.push(
      <mark key={m.index} className="rounded-sm bg-warn/30 px-0.5 text-fg">
        {m[0]}
      </mark>,
    )
    last = m.index + m[0].length
  }
  parts.push(text.slice(last))
  return <>{parts}</>
}

function searchErrorMessage(error: unknown): string | null {
  if (!(error instanceof ApiError)) return null
  if (error.code === 'invalid_regex') return `Invalid regular expression: ${error.message}`
  if (error.code === 'search_timeout') return 'The search took too long. Narrow the query (longer text, a path prefix) and try again.'
  return null
}

function SearchError({ error }: { error: unknown }) {
  const message = searchErrorMessage(error)
  if (!message) return <ErrorBox error={error} />
  return (
    <div className="m-4 flex items-start gap-2 rounded-md border border-bad bg-bad-soft p-3 text-sm" role="alert">
      <AlertTriangle className="mt-0.5 h-4 w-4 shrink-0 text-bad" aria-hidden />
      <div className="min-w-0 wrap-anywhere">{message}</div>
    </div>
  )
}

interface Ctx {
  repo: string
  ref: string
  q: string
  regex: boolean
  matchCase: boolean
}

function FileLink({ c, path, line }: { c: Ctx; path: string; line?: number | null }) {
  return (
    <Link className="wrap-anywhere font-mono text-sm" href={`${blobUrl(c.repo, c.ref, path)}${line ? `#L${line}` : ''}`}>
      {path}
      {line ? <span className="text-muted">:{line}</span> : null}
    </Link>
  )
}

function Section({ kind, data, c }: { kind: Kind; data: NonNullable<SearchResult[Kind]>; c: Ctx }) {
  if (data.items.length === 0) return <Empty>No results.</Empty>
  const hl = (text: string) => <Highlight text={text} q={c.q} regex={false} matchCase={c.matchCase} />
  switch (kind) {
    case 'code': {
      const d = data as NonNullable<SearchResult['code']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.path} className="p-3">
              <div className="mb-1 flex flex-wrap items-center gap-2">
                <FileLink c={c} path={item.path} />
                <Badge>{item.matchCount} {item.matchCount === 1 ? 'match' : 'matches'}</Badge>
              </div>
              <div className="space-y-1.5">
                {item.matches.map((m) => (
                  <Link
                    key={m.line}
                    href={`${blobUrl(c.repo, c.ref, item.path)}#L${m.line}`}
                    className="block overflow-x-auto rounded border border-line bg-subtle text-fg hover:no-underline"
                  >
                    <pre className="m-0 px-2 py-1 font-mono text-xs leading-5">
                      {(m.before ?? []).map((t, i, a) => (
                        <div key={`b${i}`} className="text-muted">
                          <span className="mr-3 inline-block w-8 select-none text-right">{m.line - a.length + i}</span>
                          {t}
                        </div>
                      ))}
                      <div>
                        <span className="mr-3 inline-block w-8 select-none text-right text-muted">{m.line}</span>
                        <Highlight text={m.text} q={c.q} regex={c.regex} matchCase={c.matchCase} />
                      </div>
                      {(m.after ?? []).map((t, i) => (
                        <div key={`a${i}`} className="text-muted">
                          <span className="mr-3 inline-block w-8 select-none text-right">{m.line + i + 1}</span>
                          {t}
                        </div>
                      ))}
                    </pre>
                  </Link>
                ))}
                {item.matchCount > item.matches.length && (
                  <Link className="text-xs" href={blobUrl(c.repo, c.ref, item.path)}>
                    + {item.matchCount - item.matches.length} more in this file
                  </Link>
                )}
              </div>
            </li>
          ))}
        </ul>
      )
    }
    case 'path': {
      const d = data as NonNullable<SearchResult['path']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.path} className="p-3">
              <FileLink c={c} path={item.path} />
            </li>
          ))}
        </ul>
      )
    }
    case 'symbol': {
      const d = data as NonNullable<SearchResult['symbol']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={`${item.path}:${item.line}:${item.name}`} className="flex flex-wrap items-center gap-2 p-3 text-sm">
              <code className="font-semibold">{hl(item.name)}</code>
              <Badge>{item.kind}</Badge>
              <FileLink c={c} path={item.path} line={item.line} />
            </li>
          ))}
        </ul>
      )
    }
    case 'docs': {
      const d = data as NonNullable<SearchResult['docs']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.id} className="p-3 text-sm">
              <div className="flex flex-wrap items-center gap-2">
                <Link href={docsUrl(c.repo, item.id)} className="font-medium">{item.title}</Link>
                <Badge>{item.section}</Badge>
                {item.outdated && <Badge tone="warn">Outdated</Badge>}
              </div>
              {item.snippet && <p className="mt-1 wrap-anywhere text-muted">{hl(item.snippet)}</p>}
            </li>
          ))}
        </ul>
      )
    }
    case 'commits': {
      const d = data as NonNullable<SearchResult['commits']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.id} className="p-3 text-sm">
              <Link href={commitUrl(c.repo, item.id)} className="wrap-anywhere font-medium">
                {hl(item.message.split('\n')[0])}
              </Link>
              <div className="mt-0.5 flex flex-wrap items-center gap-2 text-xs text-muted">
                <code>{item.id.slice(0, 10)}</code>
                <Badge>{item.branch}</Badge>
                <time dateTime={item.createdAt}>{timeAgo(item.createdAt)}</time>
              </div>
            </li>
          ))}
        </ul>
      )
    }
    case 'pulls': {
      const d = data as NonNullable<SearchResult['pulls']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.id} className="p-3 text-sm">
              <div className="flex flex-wrap items-center gap-2">
                <Link href={pullsUrl(c.repo, item.id)} className="wrap-anywhere font-medium">
                  #{item.id} {hl(item.title)}
                </Link>
                <Badge tone={item.status === 'merged' ? 'good' : item.status === 'open' ? 'accent' : 'neutral'}>{item.status}</Badge>
              </div>
              <div className="mt-0.5 flex flex-wrap items-center gap-2 text-xs text-muted">
                <code>{item.sourceBranch}</code> into <code>{item.targetBranch}</code>
                <time dateTime={item.createdAt}>{timeAgo(item.createdAt)}</time>
              </div>
            </li>
          ))}
        </ul>
      )
    }
    case 'tasks': {
      const d = data as NonNullable<SearchResult['tasks']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.taskRef} className="flex flex-wrap items-center gap-2 p-3 text-sm">
              <Link href={tasksUrl(c.repo, item.taskRef)} className="wrap-anywhere font-medium">{hl(item.taskRef)}</Link>
              {item.branch && <code className="text-xs text-muted">{item.branch}</code>}
              <Badge>{item.finished ? (item.finishStatus ?? 'finished') : 'Unfinished'}</Badge>
              {item.lastActivityAt && (
                <time className="text-xs text-muted" dateTime={item.lastActivityAt}>{timeAgo(item.lastActivityAt)}</time>
              )}
            </li>
          ))}
        </ul>
      )
    }
    case 'releases': {
      const d = data as NonNullable<SearchResult['releases']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.version} className="p-3 text-sm">
              <div className="flex flex-wrap items-center gap-2">
                <Link href={`${repoPath(c.repo)}/releases`} className="font-medium">{hl(item.version)}</Link>
                <Badge>{item.versionType}</Badge>
                <Link href={commitUrl(c.repo, item.commitId)}><code className="text-xs">{item.commitId.slice(0, 10)}</code></Link>
                <time className="text-xs text-muted" dateTime={item.createdAt}>{timeAgo(item.createdAt)}</time>
              </div>
              {item.message && <p className="mt-1 wrap-anywhere text-muted">{hl(item.message)}</p>}
            </li>
          ))}
        </ul>
      )
    }
    case 'findings': {
      const d = data as NonNullable<SearchResult['findings']>
      return (
        <ul className="divide-y divide-line">
          {d.items.map((item) => (
            <li key={item.id} className="flex flex-wrap items-center gap-2 p-3 text-sm">
              <FindingSeverityBadge severity={item.severity} />
              <FindingStatusBadge status={item.status} />
              <Link href={findingsUrl(c.repo, item.id)} className="wrap-anywhere font-medium">{hl(item.title)}</Link>
              {item.path && (
                <span className="font-mono text-xs text-muted">
                  {item.path}
                  {item.lineStart ? `:${item.lineStart}` : ''}
                </span>
              )}
            </li>
          ))}
        </ul>
      )
    }
  }
}

const KIND_TITLE: Record<Kind, string> = {
  code: 'Code',
  path: 'Files',
  symbol: 'Symbols',
  docs: 'Docs',
  commits: 'Commits',
  findings: 'Findings',
  pulls: 'Pull requests',
  tasks: 'Tasks',
  releases: 'Releases',
}

export default function SearchPage() {
  const { key: repo, info, refs } = useRepoCtx()
  const [params, setParams] = useQueryParams()
  const q = (params.get('q') ?? '').trim()
  const type = parseType(params.get('type'))
  const ref = params.get('ref') ?? info.defaultBranch
  const regex = params.get('mode') === 'regex'
  const matchCase = params.get('case') === 'true'
  const exact = params.get('exact') === 'true'
  const branch = params.get('branch') ?? ''
  const pathPrefix = params.get('path') ?? ''

  const [draft, setDraft] = useState(q)
  const [pathDraft, setPathDraft] = useState(pathPrefix)
  const [branchDraft, setBranchDraft] = useState(branch)
  useEffect(() => setDraft(q), [q])
  useEffect(() => setPathDraft(pathPrefix), [pathPrefix])
  useEffect(() => setBranchDraft(branch), [branch])

  const update = (patch: Record<string, string | null>) => {
    const next = new URLSearchParams(params)
    for (const [k, v] of Object.entries(patch)) {
      if (v === null || v === '') next.delete(k)
      else next.set(k, v)
    }
    setParams(next)
  }

  const common = { q, ref, mode: regex ? ('regex' as const) : ('text' as const), case: matchCase, exact, path: pathPrefix, branch }
  // `all` gives per-type totals for the tab counts and the overview.
  const overview = useQuery({
    queryKey: ['search', repo, 'all', common],
    queryFn: () => api.search(repo, { ...common, type: 'all' }),
    enabled: q.length > 0,
    retry: false,
    staleTime: 10_000,
  })
  const single = useInfiniteQuery({
    queryKey: ['search', repo, type, common],
    initialPageParam: 0,
    queryFn: ({ pageParam }) => api.search(repo, { ...common, type, limit: PAGE, offset: pageParam }),
    getNextPageParam: (last, pages) => {
      if (type === 'all') return undefined
      const d = last[type as Kind]
      const loaded = pages.length * PAGE
      return d && (d.hasMore ?? (d.items.length === PAGE && loaded < d.total)) ? loaded : undefined
    },
    enabled: q.length > 0 && type !== 'all',
    retry: false,
    staleTime: 10_000,
  })

  const submit = (e: FormEvent) => {
    e.preventDefault()
    update({ q: draft.trim() || null, path: pathDraft.trim() || null, branch: branchDraft.trim() || null })
  }

  const c: Ctx = { repo, ref, q, regex, matchCase }
  const counts = overview.data
  const indexInfo = (type === 'all' ? overview.data : single.data?.pages[0])?.index
  const pending = indexInfo?.pending ?? 0
  const active = type === 'all' ? overview : single
  const firstError = overview.isError ? overview.error : single.isError ? single.error : null

  return (
    <div className="space-y-4">
      <PageHeader title="Search" subtitle="Code, files, symbols and docs of this repository" />
      <form onSubmit={submit} className="space-y-2">
        <div className="flex flex-wrap items-center gap-2">
          <div className="relative min-w-[200px] flex-1">
            <Search className="pointer-events-none absolute left-2.5 top-1/2 h-4 w-4 -translate-y-1/2 text-muted" aria-hidden />
            <input
              className={`${input} pl-8`}
              value={draft}
              onChange={(e) => setDraft(e.target.value)}
              placeholder="Search code, files, symbols, docs, commits, findings"
              aria-label="Search query"
              maxLength={200}
              autoFocus
            />
          </div>
          <RefSelector refs={refs} current={ref} onSelect={(r) => update({ ref: r === info.defaultBranch ? null : r })} />
          <button type="submit" className={btnPrimary} disabled={!draft.trim()}>
            Search
          </button>
        </div>
        <div className="flex flex-wrap items-center gap-x-4 gap-y-2 text-sm">
          <label className="flex items-center gap-1.5">
            <input type="checkbox" checked={regex} onChange={(e) => update({ mode: e.target.checked ? 'regex' : null })} />
            Regex <span className="text-xs text-muted">(code only)</span>
          </label>
          <label className="flex items-center gap-1.5">
            <input type="checkbox" checked={matchCase} onChange={(e) => update({ case: e.target.checked ? 'true' : null })} />
            Case-sensitive
          </label>
          <label className="flex items-center gap-1.5">
            <input type="checkbox" checked={exact} onChange={(e) => update({ exact: e.target.checked ? 'true' : null })} />
            Exact (whole word)
          </label>
          <label className="flex min-w-[220px] flex-1 items-center gap-1.5 sm:max-w-xs">
            <span className="shrink-0">Path prefix</span>
            <input
              className={input}
              value={pathDraft}
              onChange={(e) => setPathDraft(e.target.value)}
              placeholder="src/payments/"
              aria-label="Path prefix"
            />
          </label>
          <label className="flex min-w-[200px] flex-1 items-center gap-1.5 sm:max-w-xs">
            <span className="shrink-0">Branch</span>
            <input
              className={input}
              value={branchDraft}
              onChange={(e) => setBranchDraft(e.target.value)}
              placeholder="commits, findings, pulls"
              aria-label="Branch filter"
            />
          </label>
        </div>
      </form>

      <nav className="flex gap-1 overflow-x-auto border-b border-line" aria-label="Result type">
        {TABS.map((t) => {
          const n = t.type === 'all' ? null : counts?.[t.type as Kind]?.total
          const on = t.type === type
          return (
            <Link
              key={t.type}
              href={searchUrl(repo, q, { type: t.type, ref: ref === info.defaultBranch ? undefined : ref, mode: regex ? 'regex' : undefined, case: matchCase, exact, path: pathPrefix, branch })}
              aria-current={on ? 'page' : undefined}
              className={`flex shrink-0 items-center gap-1.5 border-b-2 px-3 py-2 text-sm hover:bg-inset hover:no-underline ${
                on ? 'border-accent font-semibold text-fg' : 'border-transparent text-muted'
              }`}
            >
              {t.label}
              {n !== null && n !== undefined && <Badge>{n}</Badge>}
            </Link>
          )
        })}
      </nav>

      {pending > 0 && (
        <div className="flex items-center gap-2 rounded-md border border-warn bg-subtle p-3 text-sm" role="status">
          <AlertTriangle className="h-4 w-4 shrink-0 text-warn" aria-hidden />
          Indexing in progress, results may be incomplete.
        </div>
      )}

      {(type === 'all' || type === 'code' || type === 'symbol') && <CoverageNotice c={c} index={indexInfo} />}

      {q.length === 0 ? (
        <Box>
          <Empty>Type a query to search this repository. Press / on any page to jump to search.</Empty>
        </Box>
      ) : active.isPending && !firstError ? (
        <Spinner label="Searching" />
      ) : firstError ? (
        <Box>
          <SearchError error={firstError} />
        </Box>
      ) : type === 'all' ? (
        <div className="space-y-4">
          {KINDS.map((kind) => {
            const data = overview.data?.[kind]
            if (!data) return null
            return (
              <Box
                key={kind}
                title={`${KIND_TITLE[kind]} (${data.total}${kind === 'code' && overview.data?.code?.truncated ? '+' : ''})`}
                right={
                  data.total > data.items.length && (
                    <Link
                      className="text-xs"
                      href={searchUrl(repo, q, { type: kind, ref: ref === info.defaultBranch ? undefined : ref, mode: regex ? 'regex' : undefined, case: matchCase, exact, path: pathPrefix, branch })}
                    >
                      Show all
                    </Link>
                  )
                }
              >
                <Section kind={kind} data={data} c={c} />
              </Box>
            )
          })}
        </div>
      ) : (
        <Box>
          {(() => {
            const pages = single.data?.pages ?? []
            const kind = type as Kind
            const merged = pages.map((p) => p[kind]).filter((d): d is NonNullable<SearchResult[Kind]> => !!d)
            if (merged.length === 0) return <Empty>No results.</Empty>
            const items = merged.flatMap((d) => d.items as unknown[])
            const data = { ...merged[0], items } as unknown as NonNullable<SearchResult[Kind]>
            return (
              <>
                <Section kind={kind} data={data} c={c} />
                {single.hasNextPage && (
                  <div className="border-t border-line p-3 text-center">
                    <button type="button" className={btn} onClick={() => void single.fetchNextPage()} disabled={single.isFetching}>
                      {single.isFetchingNextPage ? 'Loading…' : 'Load more'}
                    </button>
                  </div>
                )}
              </>
            )
          })()}
        </Box>
      )}
    </div>
  )
}
