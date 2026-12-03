import { useEffect, useMemo, useRef, useState } from 'react'
import { useNavigate } from 'react-router-dom'
import { useQuery } from '@tanstack/react-query'
import { Search } from 'lucide-react'
import { api } from '../lib/api'
import { blobUrl, commitUrl, docsUrl, findingsUrl, pullsUrl, repoPath, searchUrl, tasksUrl } from '../lib/refs'
import { input } from './ui'

interface Item {
  key: string
  group: string
  label: string
  hint?: string
  to: string
}

function isTyping(t: EventTarget | null): boolean {
  const el = t as HTMLElement | null
  return !!el && (el.tagName === 'INPUT' || el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || el.isContentEditable)
}

/** Header trigger plus Cmd/Ctrl+K and `/` popup that searches the whole repository (type=all). */
export function QuickSearch({ repo, defaultBranch }: { repo: string; defaultBranch: string }) {
  const navigate = useNavigate()
  const [open, setOpen] = useState(false)
  const [value, setValue] = useState('')
  const [debounced, setDebounced] = useState('')
  const [active, setActive] = useState(0)
  const box = useRef<HTMLInputElement>(null)

  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      if (e.defaultPrevented) return
      const k = e.key.toLowerCase()
      if (k === 'k' && (e.metaKey || e.ctrlKey) && !e.altKey) {
        e.preventDefault()
        setOpen(true)
      } else if (e.key === '/' && !e.metaKey && !e.ctrlKey && !e.altKey && !isTyping(e.target)) {
        e.preventDefault()
        setOpen(true)
      }
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [])

  useEffect(() => {
    const t = setTimeout(() => setDebounced(value.trim()), 250)
    return () => clearTimeout(t)
  }, [value])

  const close = () => {
    setOpen(false)
    setValue('')
    setDebounced('')
    setActive(0)
  }

  const result = useQuery({
    queryKey: ['quick-search', repo, debounced],
    queryFn: () => api.search(repo, { q: debounced, type: 'all', limit: 5 }),
    enabled: open && debounced.length > 0,
    retry: false,
    staleTime: 10_000,
  })

  const sk = result.data?.index.skipped
  const skippedTotal = (sk?.binary ?? 0) + (sk?.tooLarge ?? 0) + (sk?.error ?? 0)

  const items = useMemo<Item[]>(() => {
    const d = result.data
    if (!d) return []
    const ref = d.ref ?? defaultBranch
    const out: Item[] = []
    d.symbol?.items.forEach((i) =>
      out.push({ key: `s${i.path}:${i.line}:${i.name}`, group: 'Symbols', label: i.name, hint: `${i.kind} ${i.path}:${i.line}`, to: `${blobUrl(repo, ref, i.path)}#L${i.line}` }))
    d.path?.items.forEach((i) =>
      out.push({ key: `p${i.path}`, group: 'Files', label: i.path, to: blobUrl(repo, ref, i.path) }))
    d.code?.items.forEach((i) =>
      out.push({ key: `c${i.path}`, group: 'Code', label: i.path, hint: i.matches[0] ? `${i.matches[0].line}: ${i.matches[0].text.trim()}` : undefined, to: `${blobUrl(repo, ref, i.path)}${i.matches[0] ? `#L${i.matches[0].line}` : ''}` }))
    d.docs?.items.forEach((i) =>
      out.push({ key: `d${i.id}`, group: 'Docs', label: i.title, hint: i.section, to: docsUrl(repo, i.id) }))
    d.findings?.items.forEach((i) =>
      out.push({ key: `f${i.id}`, group: 'Findings', label: i.title, hint: `${i.severity}, ${i.status}`, to: findingsUrl(repo, i.id) }))
    d.commits?.items.forEach((i) =>
      out.push({ key: `m${i.id}`, group: 'Commits', label: i.message.split('\n')[0], hint: i.id.slice(0, 10), to: commitUrl(repo, i.id) }))
    d.pulls?.items.forEach((i) =>
      out.push({ key: `r${i.id}`, group: 'Pull requests', label: `#${i.id} ${i.title}`, hint: i.status, to: pullsUrl(repo, i.id) }))
    d.tasks?.items.forEach((i) =>
      out.push({ key: `t${i.taskRef}`, group: 'Tasks', label: i.taskRef, hint: i.branch ?? undefined, to: tasksUrl(repo, i.taskRef) }))
    d.releases?.items.forEach((i) =>
      out.push({ key: `l${i.version}`, group: 'Releases', label: i.version, hint: i.versionType, to: `${repoPath(repo)}/releases` }))
    return out
  }, [result.data, repo, defaultBranch])

  const all = debounced ? searchUrl(repo, debounced) : ''
  const go = (to: string) => {
    close()
    navigate(to)
  }
  // index === items.length is the "See all results" row
  const total = items.length + (all ? 1 : 0)
  const current = Math.min(active, Math.max(total - 1, 0))

  const onKey = (e: React.KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.preventDefault()
      close()
    } else if (e.key === 'ArrowDown') {
      e.preventDefault()
      setActive((current + 1) % Math.max(total, 1))
    } else if (e.key === 'ArrowUp') {
      e.preventDefault()
      setActive((current - 1 + Math.max(total, 1)) % Math.max(total, 1))
    } else if (e.key === 'Enter') {
      e.preventDefault()
      const q = value.trim()
      if (!q) return
      if (current < items.length && debounced === q) go(items[current].to)
      else go(searchUrl(repo, q))
    }
  }

  useEffect(() => {
    if (open) box.current?.focus()
  }, [open])

  return (
    <>
      <button
        type="button"
        onClick={() => setOpen(true)}
        className="ml-auto flex w-full items-center gap-2 rounded-md border border-line bg-canvas px-2 py-1 text-sm text-muted hover:bg-inset sm:w-64"
        aria-label="Search this repository"
      >
        <Search className="h-3.5 w-3.5" aria-hidden />
        <span className="flex-1 text-left">Search this repository</span>
        <kbd className="rounded border border-line px-1 text-[10px]">/</kbd>
      </button>
      {open && (
        <div className="fixed inset-0 z-50 flex items-start justify-center bg-black/40 p-4 pt-[10vh]" onMouseDown={close} role="presentation">
          <div
            className="w-full max-w-xl overflow-hidden rounded-md border border-line bg-canvas shadow-xl"
            role="dialog"
            aria-label="Quick search"
            onMouseDown={(e) => e.stopPropagation()}
          >
            <div className="border-b border-line p-2">
              <input
                ref={box}
                className={input}
                value={value}
                maxLength={200}
                placeholder="Search code, files, symbols, docs, commits, findings, PRs, tasks, releases"
                aria-label="Quick search query"
                onChange={(e) => {
                  setValue(e.target.value)
                  setActive(0)
                }}
                onKeyDown={onKey}
              />
            </div>
            <ul className="max-h-[60vh] overflow-y-auto py-1" role="listbox">
              {!debounced && <li className="px-3 py-3 text-sm text-muted">Start typing to search.</li>}
              {debounced && result.isFetching && items.length === 0 && <li className="px-3 py-3 text-sm text-muted">Searching…</li>}
              {debounced && result.isError && (
                <li className="px-3 py-3 text-sm text-bad">{(result.error as Error).message}</li>
              )}
              {debounced && result.isSuccess && items.length === 0 && <li className="px-3 py-3 text-sm text-muted">No results.</li>}
              {items.map((it, i) => (
                <li key={it.key} role="option" aria-selected={i === current}>
                  {(i === 0 || items[i - 1].group !== it.group) && (
                    <div className="px-3 pb-0.5 pt-2 text-[10px] font-semibold uppercase text-muted">{it.group}</div>
                  )}
                  <button
                    type="button"
                    onMouseEnter={() => setActive(i)}
                    onClick={() => go(it.to)}
                    className={`flex w-full items-baseline gap-2 px-3 py-1 text-left text-sm ${i === current ? 'bg-subtle' : ''}`}
                  >
                    <span className="min-w-0 flex-1 truncate">{it.label}</span>
                    {it.hint && <span className="max-w-[45%] truncate text-xs text-muted">{it.hint}</span>}
                  </button>
                </li>
              ))}
              {debounced && result.isSuccess && (result.data.index.pending > 0 || skippedTotal > 0) && (
                <li className="px-3 py-1.5 text-xs text-muted">
                  {result.data.index.pending > 0 ? 'Indexing in progress. ' : ''}
                  {skippedTotal > 0 ? `${skippedTotal} file${skippedTotal === 1 ? '' : 's'} not searched by content.` : ''}
                </li>
              )}
              {all && (
                <li role="option" aria-selected={current === items.length} className="border-t border-line">
                  <button
                    type="button"
                    onMouseEnter={() => setActive(items.length)}
                    onClick={() => go(all)}
                    className={`w-full px-3 py-2 text-left text-sm ${current === items.length ? 'bg-subtle' : ''}`}
                  >
                    See all results for &ldquo;{debounced}&rdquo;
                  </button>
                </li>
              )}
            </ul>
          </div>
        </div>
      )}
    </>
  )
}
