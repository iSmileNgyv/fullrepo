'use client'

import Link from 'next/link'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { GitBranch, Tag } from 'lucide-react'
import { api } from '../lib/api'
import { firstLine, shortId, timeAgo } from '../lib/format'
import { commitUrl, compareUrl, repoPath, treeUrl } from '../lib/refs'
import { useRepoCtx } from '../components/RepoLayout'
import { Badge, Box, btn, Empty, ErrorBox, Spinner, PageHeader } from '../components/ui'

function Switch({ repo, active }: { repo: string; active: 'branches' | 'tags' }) {
  const cls = (on: boolean) =>
    `flex items-center gap-1.5 rounded-md px-3 py-1 text-sm hover:no-underline ${on ? 'bg-accent-soft font-semibold text-accent' : 'text-fg hover:bg-inset'}`
  return (
    <div className="mb-3 flex gap-1">
      <Link href={`${repoPath(repo)}/branches`} className={cls(active === 'branches')}>
        <GitBranch className="h-4 w-4" aria-hidden /> Branches
      </Link>
      <Link href={`${repoPath(repo)}/tags`} className={cls(active === 'tags')}>
        <Tag className="h-4 w-4" aria-hidden /> Tags
      </Link>
    </div>
  )
}

export function BranchesPage() {
  const { key, info, perms } = useRepoCtx()
  const client = useQueryClient()
  const canDelete = perms?.permissions.canDeleteBranch === true
  const q = useQuery({ queryKey: ['branches', key], queryFn: () => api.branches(key) })
  const [deleting, setDeleting] = useState<string | null>(null)
  const del = useMutation({
    mutationFn: (name: string) => api.deleteBranch(key, name),
    onMutate: (name) => setDeleting(name),
    onSettled: () => setDeleting(null),
    onSuccess: async () => {
      await Promise.all([
        client.invalidateQueries({ queryKey: ['branches', key] }),
        client.invalidateQueries({ queryKey: ['refs', key] }),
      ])
    },
  })
  if (q.isPending) return <Spinner />
  if (q.isError) return <ErrorBox error={q.error} />
  const list = [...q.data.branches].sort((a, b) => Number(b.default) - Number(a.default) || a.branchName.localeCompare(b.branchName))
  return (
    <div>
      <PageHeader title="Branches" subtitle="Branches of this repository, how far each is from the default branch" />
      <Switch repo={key} active="branches" />
      {del.isError && <ErrorBox error={del.error} repo={key} />}
      <Box>
        {list.length === 0 ? (
          <Empty>No branches yet.</Empty>
        ) : (
          <ul className="divide-y divide-line">
            {list.map((b) => (
              <li key={b.branchName} className="flex flex-wrap items-center gap-x-4 gap-y-1 px-3 py-2">
                <div className="flex min-w-0 flex-1 items-center gap-2">
                  <Link href={treeUrl(key, b.branchName)} className="truncate font-semibold">
                    {b.branchName}
                  </Link>
                  {b.default && <Badge tone="accent">default</Badge>}
                </div>
                {b.headCommitId && (
                  <Link href={commitUrl(key, b.headCommitId)} className="font-mono text-xs">
                    {shortId(b.headCommitId)}
                  </Link>
                )}
                <span className="text-xs text-muted">{timeAgo(b.updatedAt)}</span>
                {!b.default && b.commitsAhead != null && (
                  <span className="text-xs text-muted">
                    {b.commitsBehind} behind · {b.commitsAhead} ahead
                  </span>
                )}
                {!b.default && b.headCommitId && (
                  <Link href={compareUrl(key, info.defaultBranch, b.branchName)} className="text-xs">
                    Compare
                  </Link>
                )}
                {canDelete && !b.default && (
                  <button
                    type="button"
                    className={btn}
                    disabled={del.isPending}
                    onClick={() => {
                      if (window.confirm(`Delete branch "${b.branchName}"? This cannot be undone.`)) del.mutate(b.branchName)
                    }}
                  >
                    {deleting === b.branchName ? 'Deleting…' : 'Delete'}
                  </button>
                )}
              </li>
            ))}
          </ul>
        )}
      </Box>
    </div>
  )
}

function TagRow({ repo, name, commitId }: { repo: string; name: string; commitId: string }) {
  const c = useQuery({ queryKey: ['commit', repo, commitId], queryFn: () => api.commit(repo, commitId), staleTime: 5 * 60_000 })
  return (
    <li className="flex flex-wrap items-center gap-x-4 gap-y-1 px-3 py-2">
      <div className="flex min-w-0 flex-1 items-center gap-2">
        <Tag className="h-4 w-4 shrink-0 text-muted" aria-hidden />
        <Link href={treeUrl(repo, name)} className="truncate font-semibold">
          {name}
        </Link>
        {c.data && <span className="hidden truncate text-sm text-muted sm:inline">{firstLine(c.data.message)}</span>}
      </div>
      <Link href={commitUrl(repo, commitId)} className="font-mono text-xs">
        {shortId(commitId)}
      </Link>
      {c.data && <span className="text-xs text-muted">{timeAgo(c.data.timestamp)}</span>}
    </li>
  )
}

export function TagsPage() {
  const { key, refs, refsLoading } = useRepoCtx()
  if (refsLoading) return <Spinner />
  const tags = Object.entries(refs?.tags ?? {}).sort(([a], [b]) => b.localeCompare(a, undefined, { numeric: true }))
  return (
    <div>
      <PageHeader title="Tags" subtitle="Named points in history, newest first" />
      <Switch repo={key} active="tags" />
      <Box>
        {tags.length === 0 ? (
          <Empty>No tags yet.</Empty>
        ) : (
          <ul className="divide-y divide-line">
            {tags.map(([name, id]) => (
              <TagRow key={name} repo={key} name={name} commitId={id} />
            ))}
          </ul>
        )}
      </Box>
    </div>
  )
}
