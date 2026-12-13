'use client'

import { lazy, Suspense, useState } from 'react'
import { useMutation, useQuery, useQueryClient } from '@tanstack/react-query'
import Link from 'next/link'
import { useRouter, useParams } from 'next/navigation'
import { useQueryParams } from '../../lib/queryParams'
import { useRepoCtx } from '../../components/RepoLayout'
import { Box, btn, btnPrimary, Empty, ErrorBox, input, Spinner } from '../../components/ui'
import { api, ApiError } from '../../lib/api'
import type { ContextKind, DocPage, DocSection } from '../../lib/api'
import { docsUrl } from '../../lib/refs'
import { contextTitles } from './docParts'

const Markdown = lazy(() => import('../../components/Markdown'))

const sections: DocSection[] = ['docs', 'context', 'reports']
const kinds = Object.keys(contextTitles) as ContextKind[]

interface Form {
  title: string
  content: string
  message: string
}

function conflictVersion(error: unknown): number | null {
  if (!(error instanceof ApiError) || error.status !== 409 || error.code !== 'doc_version_conflict') return null
  const n = Number((error.body as { currentVersion?: unknown } | null)?.currentVersion)
  return Number.isInteger(n) ? n : -1
}

function EditorForm({ repo, page, create }: {
  repo: string
  page: DocPage | null
  create: { section: DocSection; contextKind: ContextKind | null; parentId: number | null } | null
}) {
  const client = useQueryClient()
  const { push: navigate } = useRouter()
  const [form, setForm] = useState<Form>({
    title: page?.title ?? (create?.contextKind ? contextTitles[create.contextKind] : ''),
    content: page?.content ?? '',
    message: '',
  })
  const [preview, setPreview] = useState(false)
  const [baseVersion, setBaseVersion] = useState(page?.version ?? 0)
  const set = (patch: Partial<Form>) => setForm((f) => ({ ...f, ...patch }))

  const save = useMutation({
    mutationFn: (base: number): Promise<DocPage> => {
      const message = form.message.trim() || undefined
      if (page) return api.updateDoc(repo, page.id, { title: form.title.trim(), content: form.content, baseVersion: base, message })
      return api.createDoc(repo, {
        section: create?.section,
        contextKind: create?.contextKind ?? undefined,
        parentId: create?.parentId ?? undefined,
        title: form.title.trim(),
        content: form.content,
        message,
      })
    },
    onSuccess: async (saved) => {
      await client.invalidateQueries({ queryKey: ['docs', repo] })
      navigate(docsUrl(repo, saved.id))
    },
  })

  const current = conflictVersion(save.error)
  const canSave = form.title.trim().length > 0 && form.title.length <= 200 && form.content.length <= 200_000 && form.message.length <= 500
  const backTo = page ? docsUrl(repo, page.id) : create?.contextKind ? docsUrl(repo, 'context') : docsUrl(repo)

  return (
    <form
      className="space-y-4"
      onSubmit={(event) => {
        event.preventDefault()
        if (canSave && !save.isPending) save.mutate(baseVersion)
      }}
    >
      <Link href={backTo} className="text-sm">← Cancel</Link>
      <h1 className="page-title">{page ? `Edit ${page.title}` : 'New page'}</h1>
      <label className="block text-sm font-medium">
        Title
        <input className={`mt-1 ${input}`} value={form.title} maxLength={200} required onChange={(e) => set({ title: e.target.value })} disabled={save.isPending} />
      </label>
      <Box
        title="Content (Markdown)"
        right={(
          <button type="button" className={btn} onClick={() => setPreview(!preview)} aria-pressed={preview}>
            {preview ? 'Edit' : 'Preview'}
          </button>
        )}
      >
        {preview ? (
          <div className="min-h-40 overflow-x-auto p-3">
            {form.content.trim()
              ? <Suspense fallback={<Spinner />}><Markdown text={form.content} /></Suspense>
              : <span className="text-muted">Nothing to preview.</span>}
          </div>
        ) : (
          <textarea
            aria-label="Content"
            className="block min-h-72 w-full resize-y bg-canvas p-3 font-mono text-sm text-fg focus:outline-none"
            value={form.content}
            maxLength={200_000}
            onChange={(e) => set({ content: e.target.value })}
            disabled={save.isPending}
          />
        )}
      </Box>
      <label className="block text-sm font-medium">
        Change message <span className="font-normal text-muted">(optional)</span>
        <input className={`mt-1 ${input}`} value={form.message} maxLength={500} onChange={(e) => set({ message: e.target.value })} disabled={save.isPending} />
      </label>
      {current !== null && (
        <div className="rounded-md border border-warn p-3 text-sm" role="alert">
          <div className="font-medium">
            {current > 0 ? `Someone saved version ${current} meanwhile.` : 'Someone saved a newer version meanwhile.'}
          </div>
          <p className="mt-1 text-muted">Your text is kept here. Open the latest version to compare, or overwrite it with your text.</p>
          <div className="mt-2 flex flex-wrap gap-2">
            {page && (
              <a className={`${btn} hover:no-underline`} href={docsUrl(repo, page.id)} target="_blank" rel="noopener noreferrer">
                Open latest version in a new tab
              </a>
            )}
            {current > 0 && (
              <button
                type="button"
                className={btn}
                disabled={save.isPending}
                onClick={() => { setBaseVersion(current); save.mutate(current) }}
              >
                Overwrite with my text
              </button>
            )}
          </div>
        </div>
      )}
      {save.isError && current === null && <ErrorBox error={save.error} />}
      <div className="flex gap-2">
        <button type="submit" className={btnPrimary} disabled={!canSave || save.isPending}>
          {save.isPending ? 'Saving…' : page ? 'Save' : 'Create page'}
        </button>
        <Link href={backTo} className={`${btn} hover:no-underline`}>Cancel</Link>
      </div>
    </form>
  )
}

export function EditDoc() {
  const { key: repo, perms } = useRepoCtx()
  const { id = '' } = useParams<{ id: string }>()
  const pageId = Number(id)
  const validId = /^\d+$/.test(id) && Number.isSafeInteger(pageId) && pageId > 0
  const detail = useQuery({
    queryKey: ['docs', repo, 'page', pageId, null],
    queryFn: () => api.doc(repo, pageId),
    enabled: validId,
    staleTime: 0,
  })
  if (perms?.permissions.canPush !== true) return <ErrorBox error={new Error('You do not have permission to edit docs.')} />
  if (!validId) return <Empty>Page not found.</Empty>
  if (detail.isPending) return <Spinner />
  if (detail.isError) return <ErrorBox error={detail.error} />
  return <EditorForm key={`${detail.data.id}/${detail.data.version}`} repo={repo} page={detail.data} create={null} />
}

export function NewDoc() {
  const { key: repo, perms } = useRepoCtx()
  const [search] = useQueryParams()
  if (perms?.permissions.canPush !== true) return <ErrorBox error={new Error('You do not have permission to create docs.')} />
  const sectionParam = search.get('section') as DocSection | null
  const section = sectionParam && sections.includes(sectionParam) ? sectionParam : 'docs'
  const kindParam = search.get('contextKind') as ContextKind | null
  const contextKind = section === 'context' && kindParam && kinds.includes(kindParam) ? kindParam : null
  const parent = Number(search.get('parentId'))
  const parentId = section === 'docs' && Number.isSafeInteger(parent) && parent > 0 ? parent : null
  if (section === 'context' && !contextKind) return <Empty>Unknown context section.</Empty>
  return <EditorForm key={`${section}/${contextKind}/${parentId}`} repo={repo} page={null} create={{ section, contextKind, parentId }} />
}
