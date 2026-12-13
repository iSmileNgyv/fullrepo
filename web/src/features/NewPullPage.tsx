'use client'

import { lazy, Suspense, useState } from 'react'
import type { FormEvent } from 'react'
import Link from 'next/link'
import { useRouter } from 'next/navigation'
import { useMutation, useQueryClient } from '@tanstack/react-query'
import { api } from '../lib/api'
import { pullsUrl } from '../lib/refs'
import { useRepoCtx } from '../components/RepoLayout'
import { Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner, PageHeader } from '../components/ui'

const Markdown = lazy(() => import('../components/Markdown'))

export default function NewPullPage() {
  const { key, info, refs, refsLoading, perms } = useRepoCtx()
  const { push: navigate } = useRouter()
  const qc = useQueryClient()
  const branches = Object.keys(refs?.branches ?? {}).sort()
  const [source, setSource] = useState('')
  const [target, setTarget] = useState('')
  const [title, setTitle] = useState('')
  const [description, setDescription] = useState('')
  const [preview, setPreview] = useState(false)
  const targetValue = target || refs?.defaultBranch || info.defaultBranch
  const create = useMutation({
    mutationFn: () =>
      api.createPull(key, {
        title: title.trim(),
        description: description.trim() || undefined,
        sourceBranch: source,
        targetBranch: targetValue,
      }),
    onSuccess: (pr) => {
      void qc.invalidateQueries({ queryKey: ['pulls', key] })
      navigate(pullsUrl(key, pr.id))
    },
  })

  if (refsLoading) return <Spinner />
  if (perms && !perms.permissions.canPush) return <Empty>You do not have permission to open pull requests here.</Empty>

  const same = source !== '' && source === targetValue
  const valid = source !== '' && !same && title.trim() !== ''
  const submit = (e: FormEvent) => {
    e.preventDefault()
    if (valid) create.mutate()
  }

  return (
    <form onSubmit={submit} className="max-w-3xl space-y-4">
      <PageHeader title="New pull request" subtitle="Propose merging one branch into another" />
      <Box>
        <div className="space-y-3 p-3">
          <div className="grid gap-3 sm:grid-cols-2">
            <label className="min-w-0 text-sm font-medium">
              Source branch
              <select value={source} onChange={(e) => setSource(e.target.value)} className={`mt-1 ${input}`} required>
                <option value="">Select a branch…</option>
                {branches.map((b) => <option key={b} value={b}>{b}</option>)}
              </select>
            </label>
            <label className="min-w-0 text-sm font-medium">
              Target branch
              <select value={targetValue} onChange={(e) => setTarget(e.target.value)} className={`mt-1 ${input}`}>
                {branches.map((b) => <option key={b} value={b}>{b}</option>)}
              </select>
            </label>
          </div>
          {same && <p className="text-sm text-bad">Source and target branches must differ.</p>}
          <label className="block text-sm font-medium">
            Title
            <input value={title} onChange={(e) => setTitle(e.target.value)} maxLength={200} required className={`mt-1 ${input}`} />
          </label>
          <div>
            <div className="mb-1 flex items-center justify-between text-sm font-medium">
              <label htmlFor="pr-desc">Description</label>
              <button type="button" className="text-xs font-normal" onClick={() => setPreview(!preview)}>
                {preview ? 'Edit' : 'Preview'}
              </button>
            </div>
            {preview ? (
              <div className="min-h-24 rounded-md border border-line p-3">
                {description.trim() ? <Suspense fallback={<Spinner />}><Markdown text={description} /></Suspense> : <span className="text-muted">Nothing to preview.</span>}
              </div>
            ) : (
              <textarea id="pr-desc" value={description} onChange={(e) => setDescription(e.target.value)} maxLength={4000} rows={8} className={input} />
            )}
            <div className="mt-1 text-right text-xs text-muted">{description.length}/4000</div>
          </div>
        </div>
      </Box>
      {create.isError && <ErrorBox error={create.error} />}
      <div className="flex gap-2">
        <button type="submit" className={btnPrimary} disabled={!valid || create.isPending}>
          {create.isPending ? 'Creating…' : 'Create pull request'}
        </button>
        <Link href={pullsUrl(key)} className={`${btn} hover:no-underline`}>Cancel</Link>
      </div>
    </form>
  )
}
