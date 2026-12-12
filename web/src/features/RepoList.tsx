'use client'

import { useState } from 'react'
import type { FormEvent } from 'react'
import Link from 'next/link'
import * as Dialog from '@radix-ui/react-dialog'
import { toast } from 'sonner'
import { useRouter } from 'next/navigation'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { ArrowRight, ArrowUpDown, GitBranch, Globe, Layers3, Lock, Plus, Search, X } from 'lucide-react'
import { api } from '../lib/api'
import { timeAgo } from '../lib/format'
import { btn, Empty, ErrorBox, input, Skeleton } from '../components/ui'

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
        <Dialog.Content className="form-dialog workbench-palette">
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
          <button type="submit" className="pilot-button pilot-button--primary" disabled={create.isPending}>
            Create repository
          </button>
        </div>
      </form>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  )
}

const filters = [
  { key: 'all', label: 'All repositories' },
  { key: 'private', label: 'Private' },
  { key: 'public', label: 'Public' },
] as const

export default function RepoList() {
  const repos = useQuery({ queryKey: ['repositories'], queryFn: api.repositories })
  const [filter, setFilter] = useState('')
  const [visibility, setVisibility] = useState<(typeof filters)[number]['key']>('all')
  const [sort, setSort] = useState<'activity' | 'name'>('activity')
  const [creating, setCreating] = useState(false)
  const q = filter.trim().toLowerCase()
  const shown = (repos.data ?? [])
    .filter((r) => visibility === 'all' || r.privateRepo === (visibility === 'private'))
    .filter((r) => !q || r.name.toLowerCase().includes(q) || (r.description ?? '').toLowerCase().includes(q))
    .sort((a, b) => {
      const byDate = Date.parse(b.updatedAt ?? b.createdAt) - Date.parse(a.updatedAt ?? a.createdAt)
      return (sort === 'activity' ? byDate : 0) || a.name.localeCompare(b.name)
    })

  return (
    <section className="pilot-content catalog">
      <header className="catalog-heading">
        <h1 className="workbench-title">Repositories</h1>
        <button type="button" className="pilot-button pilot-button--primary" onClick={() => setCreating(true)}>
          <Plus size={16} aria-hidden /> New repository
        </button>
      </header>
      <div className="catalog-toolbar">
        <div className="catalog-filters" role="group" aria-label="Repository visibility">
          {filters.map(({ key, label }) => (
            <button key={key} type="button" aria-pressed={visibility === key} onClick={() => setVisibility(key)}>{label}</button>
          ))}
        </div>
        <div className="catalog-controls">
          <label className="catalog-search">
            <Search size={15} aria-hidden />
            <input placeholder="Filter repositories…" value={filter}
              onChange={(event) => setFilter(event.target.value)} aria-label="Find a repository" />
          </label>
          <label className="catalog-sort">
            <ArrowUpDown size={14} aria-hidden />
            <select value={sort} onChange={(event) => setSort(event.target.value === 'name' ? 'name' : 'activity')} aria-label="Sort repositories">
              <option value="activity">Recently updated</option>
              <option value="name">Name A–Z</option>
            </select>
          </label>
        </div>
      </div>
      {repos.isPending ? <Skeleton label="Loading repositories" /> : repos.isError ? (
        <ErrorBox error={repos.error} />
      ) : (
        <div className="catalog-results">
          <div className="catalog-labels" aria-hidden>
            <span>Repository <span className="catalog-count">{shown.length}</span></span>
            <span>Branch</span><span>Updated</span><span />
          </div>
          {shown.length === 0 ? <Empty>{q || visibility !== 'all' ? 'No repositories match these filters.' : 'No repositories yet.'}</Empty> : (
            <ul>
              {shown.map((r) => (
                <li key={r.id}>
                  <Link href={`/${encodeURIComponent(r.key)}`} className="catalog-row" prefetch={false}>
                    <div className="catalog-repo">
                      <span className="catalog-repo-mark"><Layers3 size={19} aria-hidden /></span>
                      <div className="min-w-0">
                        <div className="catalog-repo-name">
                          <span>{r.name}</span>
                          <span className="pilot-badge">{r.privateRepo ? <Lock size={11} aria-hidden /> : <Globe size={11} aria-hidden />}{r.privateRepo ? 'Private' : 'Public'}</span>
                        </div>
                        {r.description && <p>{r.description}</p>}
                        <span className="catalog-mobile-meta">{r.defaultBranch && `${r.defaultBranch} · `}{timeAgo(r.updatedAt ?? r.createdAt)}</span>
                      </div>
                    </div>
                    <span className="catalog-branch">{r.defaultBranch && <><GitBranch size={13} aria-hidden /><span className="truncate">{r.defaultBranch}</span></>}</span>
                    <span className="catalog-updated">{timeAgo(r.updatedAt ?? r.createdAt)}</span>
                    <ArrowRight size={15} className="catalog-arrow" aria-hidden />
                  </Link>
                </li>
              ))}
            </ul>
          )}
        </div>
      )}
      {creating && <NewRepositoryDialog onClose={() => setCreating(false)} />}
    </section>
  )
}
