import { useState } from 'react'
import type { FormEvent } from 'react'
import { Link, useNavigate } from 'react-router-dom'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { BookMarked, Globe, Lock, Plus, Search, X } from 'lucide-react'
import { api } from '../lib/api'
import { timeAgo } from '../lib/format'
import { Badge, Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../components/ui'

function NewRepositoryDialog({ onClose }: { onClose: () => void }) {
  const navigate = useNavigate()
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
      void client.invalidateQueries({ queryKey: ['repositories'] })
      navigate(`/${encodeURIComponent(repo.key)}`)
    },
  })
  const submit = (e: FormEvent) => {
    e.preventDefault()
    create.mutate()
  }
  return (
    <div
      className="fixed inset-0 z-40 flex items-start justify-center bg-black/50 p-4 pt-[10vh]"
      role="dialog"
      aria-modal="true"
      aria-label="New repository"
    >
      <form onSubmit={submit} className="w-full max-w-md rounded-md border border-line bg-canvas p-4 shadow-xl">
        <div className="mb-3 flex items-center justify-between">
          <h2 className="text-base font-semibold">New repository</h2>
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
    </div>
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
    <main className="mx-auto max-w-[1280px] px-4 py-6">
      <div className="mb-4 flex flex-wrap items-center gap-2">
        <h1 className="mr-auto text-xl font-semibold">Repositories</h1>
        <div className="relative w-full sm:w-72">
          <Search className="pointer-events-none absolute left-2.5 top-2 h-4 w-4 text-muted" aria-hidden />
          <input
            className={`${input} pl-8`}
            placeholder="Find a repository…"
            value={filter}
            onChange={(e) => setFilter(e.target.value)}
            aria-label="Find a repository"
          />
        </div>
        <button type="button" className={btnPrimary} onClick={() => setCreating(true)}>
          <Plus className="h-4 w-4" aria-hidden />
          New repository
        </button>
      </div>
      {repos.isPending ? (
        <Spinner />
      ) : repos.isError ? (
        <ErrorBox error={repos.error} />
      ) : shown.length === 0 ? (
        <Box>
          <Empty>{q ? 'No repositories match your search.' : 'No repositories yet.'}</Empty>
        </Box>
      ) : (
        <Box>
          <ul className="divide-y divide-line">
            {shown.map((r) => (
              <li key={r.id} className="flex items-start gap-3 p-3 hover:bg-subtle">
                <BookMarked className="mt-1 h-4 w-4 shrink-0 text-muted" aria-hidden />
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <Link to={`/${encodeURIComponent(r.key)}`} className="font-semibold">
                      {r.name}
                    </Link>
                    <Badge>
                      {r.privateRepo ? (
                        <Lock className="mr-1 h-3 w-3" aria-hidden />
                      ) : (
                        <Globe className="mr-1 h-3 w-3" aria-hidden />
                      )}
                      {r.privateRepo ? 'Private' : 'Public'}
                    </Badge>
                  </div>
                  {r.description && <p className="mt-0.5 text-sm text-muted">{r.description}</p>}
                </div>
                <div className="shrink-0 text-xs text-muted">
                  Updated {timeAgo(r.updatedAt ?? r.createdAt)}
                </div>
              </li>
            ))}
          </ul>
        </Box>
      )}
      {creating && <NewRepositoryDialog onClose={() => setCreating(false)} />}
    </main>
  )
}
