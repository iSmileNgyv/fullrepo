'use client'

import { useEffect, useMemo, useRef, useState } from 'react'
import { useRouter } from 'next/navigation'
import { useQuery } from '@tanstack/react-query'
import * as Dialog from '@radix-ui/react-dialog'
import { Command } from 'cmdk'
import { ArrowUpRight, BookMarked, Search } from 'lucide-react'
import { api } from '../lib/api'
import { blobUrl, commitUrl, docsUrl, findingsUrl, pullsUrl, repoPath, searchUrl, tasksUrl } from '../lib/refs'
import type { NavItem } from './AppShell'

interface Item {
  key: string
  group: string
  label: string
  hint?: string
  to: string
}

export function QuickSearch({ repository, commands, workbench }: {
  repository?: { key: string; branch: string }
  commands: NavItem[]
  workbench?: boolean
}) {
  const router = useRouter()
  const trigger = useRef<HTMLButtonElement>(null)
  const [open, setOpen] = useState(false)
  const [value, setValue] = useState('')
  const [debounced, setDebounced] = useState('')
  const repo = repository?.key ?? ''
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.altKey) return
      const shortcut = (event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k'
      const target = event.target
      const editing = target instanceof HTMLElement && (target.matches('input, textarea, select') || target.isContentEditable)
      if (!shortcut && !(repo && event.key === '/' && !event.metaKey && !event.ctrlKey && !editing)) return
      event.preventDefault()
      setOpen(true)
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [repo])
  useEffect(() => {
    const timer = setTimeout(() => setDebounced(value.trim()), 250)
    return () => clearTimeout(timer)
  }, [value])

  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories, enabled: open })
  const result = useQuery({
    queryKey: ['quick-search', repo, debounced],
    queryFn: () => api.search(repo, { q: debounced, type: 'all', limit: 5 }),
    enabled: open && !!repo && !!debounced,
    retry: false,
    staleTime: 10_000,
  })

  const skipped = result.data?.index.skipped
  const skippedTotal = (skipped?.binary ?? 0) + (skipped?.tooLarge ?? 0) + (skipped?.error ?? 0)
  const items = useMemo<Item[]>(() => {
    const d = result.data
    if (!d) return []
    const ref = d.ref ?? repository?.branch ?? ''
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
  }, [result.data, repo, repository?.branch])


  const query = value.trim().toLowerCase()
  const matches = (label: string) => label.toLowerCase().includes(query)
  const navigation = commands.filter(({ label }) => matches(label))
  const repositories = (repos.data ?? []).filter(({ name }) => matches(name)).slice(0, 8)
  const groups = [...new Set(items.map((item) => item.group))]
  const close = (next: boolean) => {
    setOpen(next)
    if (!next) {
      setValue('')
      setDebounced('')
    }
  }
  const go = (href: string) => {
    close(false)
    const target = new URL(href, window.location.href)
    if (target.pathname === window.location.pathname && target.search === window.location.search && target.hash) {
      window.location.hash = target.hash
      return
    }
    router.push(href)
  }
  const showingResults = !!repo && !!query && debounced.toLowerCase() === query

  return (
    <>
      <button ref={trigger} type="button" className="palette-trigger" aria-label="Open command palette" aria-keyshortcuts="Meta+K Control+K" onClick={() => setOpen(true)}>
        <Search size={15} aria-hidden /><span>{repo ? 'Search repository…' : 'Find anything…'}</span><kbd>⌘ K</kbd>
      </button>
      <Dialog.Root open={open} onOpenChange={close}>
        <Dialog.Portal>
          <Dialog.Overlay className="dialog-overlay" />
          <Dialog.Content className={workbench ? "command-dialog workbench-palette" : "command-dialog"} onCloseAutoFocus={(event) => { event.preventDefault(); trigger.current?.focus() }}>
            <Dialog.Title className="sr-only">Command palette</Dialog.Title>
            <Dialog.Description className="sr-only">Navigate FullRepo or search repository content.</Dialog.Description>
            <Command label="FullRepo commands" shouldFilter={false}>
              <div className="command-input">
                <Search size={18} aria-hidden />
                <Command.Input value={value} onValueChange={setValue} maxLength={200} placeholder={repo ? 'Search code or jump to a page…' : 'Find a repository or page…'} />
                <kbd>Esc</kbd>
              </div>
              <Command.List className="command-results">
                {navigation.length > 0 && <Command.Group heading="Pages">{navigation.map(({ to, label, icon: Icon }) => (
                  <Command.Item key={to} value={`page:${to}`} onSelect={() => go(to)}><Icon size={15} aria-hidden /><span>{label}</span></Command.Item>
                ))}</Command.Group>}
                {repo && query && (
                  <Command.Item value="search-all" onSelect={() => go(searchUrl(repo, value.trim()))}>
                    <Search size={15} aria-hidden /><span>Search this repository for “{value.trim()}”</span><ArrowUpRight size={13} aria-hidden />
                  </Command.Item>
                )}
                {showingResults && result.isFetching && <div className="command-message" role="status">Searching repository…</div>}
                {showingResults && result.isError && <div className="command-message text-bad" role="alert">{result.error.message}</div>}
                {showingResults && result.isSuccess && items.length === 0 && <div className="command-message">No repository results.</div>}
                {showingResults && groups.map((group) => (
                  <Command.Group heading={group} key={group}>
                    {items.filter((item) => item.group === group).map((item) => (
                      <Command.Item key={item.key} value={item.key} onSelect={() => go(item.to)}>
                        <span>{item.label}</span>{item.hint && <small>{item.hint}</small>}
                      </Command.Item>
                    ))}
                  </Command.Group>
                ))}
                {showingResults && result.isSuccess && (result.data.index.pending > 0 || skippedTotal > 0) && (
                  <div className="command-message">
                    {result.data.index.pending > 0 && 'Indexing in progress. '}
                    {skippedTotal > 0 && `${skippedTotal} file${skippedTotal === 1 ? '' : 's'} skipped in content search.`}
                  </div>
                )}
                {repositories.length > 0 && <Command.Group heading="Repositories">{repositories.map(({ key, name }) => (
                  <Command.Item key={key} value={`repo:${key}`} onSelect={() => go(repoPath(key))}><BookMarked size={15} aria-hidden /><span>{name}</span></Command.Item>
                ))}</Command.Group>}
                {!repo && <Command.Empty className="command-message">{repos.isError ? repos.error.message : repos.isPending ? 'Loading repositories…' : 'No matching pages or repositories.'}</Command.Empty>}
              </Command.List>
              <div className="command-footer"><span><kbd>↑</kbd> <kbd>↓</kbd> Navigate</span><span><kbd>↵</kbd> Open</span></div>
            </Command>
          </Dialog.Content>
        </Dialog.Portal>
      </Dialog.Root>
    </>
  )
}
