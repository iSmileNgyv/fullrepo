'use client'

import { useState } from 'react'
import type { FormEvent } from 'react'
import Link from 'next/link'
import * as Dialog from '@radix-ui/react-dialog'
import { toast } from 'sonner'
import { useRouter } from 'next/navigation'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ArrowUpRight, BookMarked, GitBranch, Globe, Lock, Plus, Search, X } from 'lucide-react'
import { api } from '../lib/api'
import { timeAgo } from '../lib/format'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Skeleton } from '../components/ui'

function NewRepositoryDialog({ onClose }: { onClose: () => void }) {
  const { push: navigate } = useRouter()
  const client = useQueryClient()
  const [name, setName] = useState('')
  const [description, setDescription] = useState('')
  const [privateRepo, setPrivateRepo] = useState(true)
  const create = useMutation({
    mutationFn: () =>
      api.createRepository({
        name: name.trim(),
        description: description.trim() || undefined,
        privateRepo,
      }),
    onSuccess: (repo) => {
      toast.success('Repository created')
      onClose()
      void client.invalidateQueries({ queryKey: ['repositories'] })
      navigate(`/${encodeURIComponent(repo.key)}`)
    },
  })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    create.mutate()
  }
  return (
    <Dialog.Root open onOpenChange={(open) => { if (!open) onClose() }}>
      <Dialog.Portal>
        <Dialog.Overlay className="dialog-overlay" />
        <Dialog.Content className="form-dialog">
          <form onSubmit={submit} className="p-5">
            <div className="mb-3 flex items-center justify-between">
              <Dialog.Title className="text-base font-semibold">New repository</Dialog.Title>
              <Dialog.Description className="sr-only">Set the repository name and visibility.</Dialog.Description>
          <button type="button" onClick={onClose} className="rounded p-1 hover:bg-inset" aria-label="Close">
            <X className="h-4 w-4" />
          </button>
        </div>
        <label className="mb-3 block text-sm">
          <span className="mb-1 block font-medium">Name</span>
          <input
            className={input}
            value={name}
            onChange={(e) => setName(e.target.value)}
            required
            minLength={3}
            maxLength={100}
            pattern="[a-zA-Z0-9_\-]+"
            title="3-100 characters: letters, digits, - and _"
            autoFocus
          />
        </label>
        <label className="mb-3 block text-sm">
          <span className="mb-1 block font-medium">Description (optional)</span>
          <input
            className={input}
            value={description}
            onChange={(e) => setDescription(e.target.value)}
            maxLength={500}
          />
        </label>
        <fieldset className="mb-4 text-sm">
          <legend className="mb-1 font-medium">Visibility</legend>
          <label className="mr-4 inline-flex items-center gap-1.5">
            <input type="radio" checked={privateRepo} onChange={() => setPrivateRepo(true)} /> Private
          </label>
          <label className="inline-flex items-center gap-1.5">
            <input type="radio" checked={!privateRepo} onChange={() => setPrivateRepo(false)} /> Public
          </label>
        </fieldset>
        {create.isError && <ErrorBox error={create.error} />}
        <div className="flex justify-end gap-2">
          <button type="button" className={btn} onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className={btnPrimary} disabled={create.isPending}>
            Create repository
          </button>
        </div>
      </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}

export default function RepoList() {
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const [filter, setFilter] = useState('')
  const [creating, setCreating] = useState(false)
  const q = filter.trim().toLowerCase()
  const shown = (repos.data ?? [])
    .filter((r) => !q || r.name.toLowerCase().includes(q) || (r.description ?? '').toLowerCase().includes(q))
    .sort((a, b) => a.name.localeCompare(b.name))

  return (
    <section className="max-w-6xl">
      <div className="mb-5 flex flex-wrap items-start justify-between gap-3">
        <div>
          <h1 className="page-title">Repositories</h1>
          <p className="mt-1 text-sm text-muted">Browse source, review changes, and manage repository access.</p>
        </div>
        <button type="button" className={btnPrimary} onClick={() => setCreating(true)}>
          <Plus className="h-4 w-4" aria-hidden /> New repository
        </button>
      </div>
      <div className="mb-3 flex items-center justify-between gap-3">
        <div className="relative max-w-sm flex-1">
          <Search className="pointer-events-none absolute left-2.5 top-2 h-4 w-4 text-muted" aria-hidden />
          <input className={`${input} pl-8`} placeholder="Filter repositories…" value={filter}
            onChange={(event) => setFilter(event.target.value)} aria-label="Find a repository" />
        </div>
        {repos.data && <span className="text-xs text-muted">{shown.length} {shown.length === 1 ? 'repository' : 'repositories'}</span>}
      </div>
      {repos.isPending ? <Skeleton label="Loading repositories" /> : repos.isError ? (
        <ErrorBox error={repos.error} />
      ) : shown.length === 0 ? (
        <Box><Empty>{q ? 'No repositories match your search.' : 'No repositories yet.'}</Empty></Box>
      ) : (
        <Box>
          <div className="hidden items-center justify-between border-b border-line bg-subtle px-4 py-2 text-xs font-medium text-muted sm:flex">
            <span>Repository</span><span>Last updated</span>
          </div>
          <ul className="divide-y divide-line">
            {shown.map((r) => (
              <li key={r.id}>
                <Link href={`/${encodeURIComponent(r.key)}`} className="flex min-w-0 items-start gap-3 p-3 text-fg hover:bg-subtle hover:no-underline sm:px-4">
                  <span className="repo-mark"><BookMarked size={17} aria-hidden /></span>
                  <div className="min-w-0 flex-1">
                    <div className="flex flex-wrap items-center gap-2">
                      <span className="font-semibold wrap-anywhere">{r.name}</span>
                      <Badge>{r.privateRepo ? <Lock size={11} aria-hidden /> : <Globe size={11} aria-hidden />}{r.privateRepo ? 'Private' : 'Public'}</Badge>
                      {r.defaultBranch && <span className="hidden items-center gap-1 font-mono text-xs text-muted md:inline-flex"><GitBranch size={12} aria-hidden />{r.defaultBranch}</span>}
                    </div>
                    {r.description && <p className="mt-0.5 wrap-anywhere text-sm text-muted">{r.description}</p>}
                    <div className="mt-1 text-xs text-muted sm:hidden">Updated {timeAgo(r.updatedAt ?? r.createdAt)}</div>
                  </div>
                  <span className="hidden shrink-0 self-center text-xs text-muted sm:inline">{timeAgo(r.updatedAt ?? r.createdAt)}</span>
                  <ArrowUpRight size={15} className="shrink-0 self-center text-muted" aria-hidden />
                </Link>
              </li>
            ))}
          </ul>
        </Box>
      )}
      {creating && <NewRepositoryDialog onClose={() => setCreating(false)} />}
    </section>
  )
}
